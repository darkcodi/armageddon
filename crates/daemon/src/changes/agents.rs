//! Receipts from the store's writer. A later read of the newest 50 entries cannot
//! recover a long burst or a replacement of an older tool row.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{MutexGuard, PoisonError};

use armageddon_core::store::AskChanges;
use armageddon_proto::local_api::agents::asks::AskRow;
use armageddon_proto::local_api::agents::transcript::Entry;
use armageddon_proto::local_api::bounds::MAX_PAGE_BYTES;
use armageddon_proto::local_api::{AskId, SessionId};

use super::{Changes, MAX_NOTICES};

#[derive(Debug, Default)]
pub(super) struct Feed {
    asks: Asks,
    streams: HashMap<SessionId, Entries>,
}

/// Only actionable arrivals need a notice. Keep final rows even for waits
/// which began and ended between two reads.
#[derive(Debug, Default)]
pub(crate) struct Asks {
    pub asked: HashSet<AskId>,
    pub removed: Vec<AskRow>,
    bytes: usize,
    pub lost: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Entries {
    pub rows: BTreeMap<u64, (Entry, usize)>,
    pub lost: bool,
    bytes: usize,
}

impl Changes {
    fn feed(&self) -> MutexGuard<'_, Feed> {
        self.agents.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session or its asks changed, in the committing writer job. Every writer of a session's
    /// state or of an ask calls it, so a board card's agent and line are pushed when they
    /// change: the Coder's job store's writers too, whose job row gives [`Line::Fixing`].
    ///
    /// [`Line::Fixing`]: armageddon_proto::local_api::workstreams::Line::Fixing
    pub(crate) fn session(&self, asks: &AskChanges) {
        if !asks.is_empty() {
            let mut feed = self.feed();
            let q = &mut feed.asks;
            if q.asked.len() + q.removed.len() + asks.asked.len() + asks.removed.len() > MAX_NOTICES
            {
                q.lost = true;
            } else if !q.lost {
                q.asked.extend(asks.asked.iter().map(|a| a.id.clone()));
                for row in &asks.removed {
                    q.bytes += serde_json::to_vec(row).map_or(MAX_PAGE_BYTES + 1, |v| v.len());
                    if q.bytes > MAX_PAGE_BYTES {
                        q.lost = true;
                        break;
                    }
                    q.removed.push(row.clone());
                }
            }
        }
        let mut dirty = self.dirty();
        dirty.agents = true;
        // A session's state is its workstream's card's agent, and its asks the card's line and
        // needs: the list is read again on every session write, and only heads that differ go.
        dirty.workstreams = true;
        if !asks.is_empty() {
            dirty.proposals = true;
        }
        drop(dirty);
        self.wake.notify_one();
    }

    pub(crate) fn take_asks(&self) -> Asks {
        std::mem::take(&mut self.feed().asks)
    }

    /// Called by the first subscriber's snapshot job, before the next writer.
    pub(crate) fn watch_session(&self, id: &SessionId) {
        self.feed().streams.insert(id.clone(), Entries::default());
    }

    pub(crate) fn forget_session(&self, id: &SessionId) {
        self.feed().streams.remove(id);
    }

    pub(crate) fn entry(&self, id: &SessionId, mut entry: Entry) {
        if !self.feed().streams.contains_key(id) {
            return;
        }
        entry.fit();
        let size = |e: &Entry| serde_json::to_vec(e).map_or(MAX_PAGE_BYTES + 1, |v| v.len());
        let bytes = size(&entry);
        let mut feed = self.feed();
        let Some(q) = feed.streams.get_mut(id) else {
            return;
        };
        if q.lost {
            return;
        }
        let wake = q.rows.is_empty();
        if let Some((_, old)) = q.rows.insert(entry.n, (entry, bytes)) {
            q.bytes = q.bytes.saturating_sub(old);
        }
        q.bytes += bytes;
        if q.rows.len() > crate::api::topics::TOPIC_CAPACITY || q.bytes > MAX_PAGE_BYTES {
            q.rows.clear();
            q.lost = true;
        }
        drop(feed);
        if wake {
            self.wake.notify_one();
        }
    }

    pub(crate) fn entries_pending(&self) -> bool {
        self.feed()
            .streams
            .values()
            .any(|q| q.lost || !q.rows.is_empty())
    }

    pub(crate) fn take_entries(&self, id: &SessionId) -> Option<Entries> {
        let mut feed = self.feed();
        let q = feed.streams.get_mut(id)?;
        (q.lost || !q.rows.is_empty()).then(|| std::mem::take(q))
    }

    pub(crate) fn subscriptions_changed(&self) {
        self.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_proto::local_api::agents::transcript::{EntryWhat, MAX_WORDS_CHARS};

    #[test]
    fn the_byte_bound_counts_only_latest_replacements_and_detach_discards_the_queue()
    -> Result<(), Box<dyn std::error::Error>> {
        let changes = Changes::default();
        let id = SessionId::try_from("ses_01JFN0000000000INVESTIGAT1")?;
        let at = jiff::Timestamp::now().into();
        let row = |n| Entry {
            n,
            at,
            what: EntryWhat::Words {
                text: "a".repeat(MAX_WORDS_CHARS),
            },
        };
        changes.entry(&id, row(1));
        assert!(!changes.entries_pending());
        changes.watch_session(&id);
        // One more than fits by bytes, but fewer than the count limit.
        let count = u64::try_from(MAX_PAGE_BYTES / MAX_WORDS_CHARS + 1)?;
        for _ in 0..count {
            changes.entry(&id, row(1));
        }
        let q = changes.take_entries(&id).ok_or("no entries")?;
        assert!(!q.lost);
        assert_eq!(q.rows.len(), 1);
        for n in 1..=count {
            changes.entry(&id, row(n));
        }
        let q = changes.take_entries(&id).ok_or("missing overflow")?;
        assert!(q.lost && q.rows.is_empty());
        changes.entry(&id, row(1));
        changes.forget_session(&id);
        assert!(!changes.entries_pending());
        Ok(())
    }
}
