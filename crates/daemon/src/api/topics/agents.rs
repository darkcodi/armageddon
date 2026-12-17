//! One cached image per watched session, at exactly its hub's sequence. Pending
//! entries are in Changes until the deadline, even when another client joins.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use armageddon_core::store::{Store, StoreError};
use armageddon_proto::local_api::agents::{
    AgentList, AgentSession, AgentsChange, SessionBrief, SessionChange,
};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, PushData, SessionId, Snapshot};
use tokio::time::Instant;

use super::{Ask, Hub, Subscription, Which, internal};
use crate::changes::{Changes, agents::Entries};

const MAX_WATCHED: usize = 16;
const INTERVAL: Duration = Duration::from_millis(250);

/// Held only by the subscribers. Wake the sole publisher to retire an unused hub.
pub(in crate::api) struct Lease(Arc<Changes>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.subscriptions_changed();
    }
}

struct Watch {
    hub: Arc<Hub>,
    image: AgentSession,
    users: Weak<Lease>,
}

pub(super) struct Agents {
    capacity: usize,
    hub: Arc<Hub>,
    list: Option<AgentList>,
    watches: HashMap<SessionId, Watch>,
    pub next_flush: Instant,
    failed: bool,
}

pub(super) struct Plan {
    list: bool,
    new: Vec<SessionId>,
    existing: Vec<SessionId>,
    heads: bool,
    flush: bool,
}

#[derive(Default)]
pub(super) struct Read {
    list: Option<AgentList>,
    new: Vec<AgentSession>,
    heads: Vec<SessionBrief>,
    streams: Vec<(AgentSession, Entries)>,
    gone: Vec<SessionId>,
}

impl Plan {
    pub fn needed(&self) -> bool {
        self.list || !self.new.is_empty() || !self.existing.is_empty()
    }

    /// Shares live::read's job. The store cannot commit another entry between
    /// draining a stream and reading its image, or before a new watch attaches.
    pub fn read(self, s: &Store, changes: &Changes) -> Result<Read, StoreError> {
        let mut read = Read {
            list: self.list.then(|| s.agents_snapshot()).transpose()?,
            ..Read::default()
        };
        for id in self.existing {
            if let Some(entries) = self.flush.then(|| changes.take_entries(&id)).flatten() {
                if let Some(image) = s.agent_session(&id)? {
                    read.streams.push((image, entries));
                } else {
                    read.gone.push(id);
                }
            } else if self.heads {
                if let Some(head) = s.session_brief(&id)? {
                    read.heads.push(head);
                } else {
                    read.gone.push(id);
                }
            }
        }
        for id in self.new {
            if let Some(image) = s.agent_session(&id)? {
                read.new.push(image);
            }
        }
        for image in &read.new {
            changes.watch_session(&image.head.id);
        }
        Ok(read)
    }
}

impl Agents {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            hub: Arc::new(Hub::new(capacity)),
            list: None,
            watches: HashMap::new(),
            next_flush: Instant::now(),
            failed: false,
        }
    }

    pub fn reap(&mut self, changes: &Changes) {
        self.watches.retain(|id, watch| {
            if watch.users.strong_count() == 0 {
                changes.forget_session(id);
                return false;
            }
            true
        });
    }

    pub fn plan(&self, asks: &[Ask], changed: bool, changes: &Changes) -> Plan {
        let flush = changes.entries_pending() && Instant::now() >= self.next_flush;
        let mut new = Vec::new();
        let mut list = changed && self.list.is_some();
        for ask in asks {
            match ask {
                Ask::Subscribe {
                    which: Which::Agents,
                    ..
                } => list |= self.list.is_none(),
                Ask::Subscribe {
                    which: Which::Agent(id),
                    ..
                } if self.watches.len() + new.len() < MAX_WATCHED
                    && !self.watches.contains_key(id)
                    && !new.contains(id) =>
                {
                    new.push(id.clone())
                }
                _ => {}
            }
        }
        let existing = if flush || changed {
            self.watches.keys().cloned().collect()
        } else {
            Vec::new()
        };
        Plan {
            list,
            new,
            existing,
            heads: changed,
            flush,
        }
    }

    pub fn subscribe(&self) -> Result<Subscription, ApiError> {
        let list = self
            .list
            .clone()
            .ok_or_else(|| internal("the agent list couldn't be read"))?;
        self.hub.subscribe(Snapshot::Agents(Box::new(list)), None)
    }

    pub fn session(
        &mut self,
        id: SessionId,
        changes: &Arc<Changes>,
    ) -> Result<Subscription, ApiError> {
        let Some(watch) = self.watches.get_mut(&id) else {
            return Err(if self.failed {
                internal("the agent session couldn't be read")
            } else if self.watches.len() >= MAX_WATCHED {
                ApiError::new(
                    ApiErrorCode::Unavailable,
                    "too many agent sessions are being watched",
                )
            } else {
                ApiError::new(ApiErrorCode::NotFound, "no such session")
            });
        };
        let lease = watch
            .users
            .upgrade()
            .unwrap_or_else(|| Arc::new(Lease(changes.clone())));
        watch.users = Arc::downgrade(&lease);
        watch.hub.subscribe(
            Snapshot::Agent(id, Box::new(watch.image.clone())),
            Some(lease),
        )
    }

    pub fn lose(&mut self, changes: &Changes) {
        self.failed = true;
        self.list = None;
        self.hub.reset();
        for (id, watch) in self.watches.drain() {
            changes.forget_session(&id);
            watch.hub.reset();
        }
    }

    pub fn take(&mut self, read: Read, changes: &Changes) {
        self.failed = false;
        if let Some(list) = read.list {
            if let Some(old) = &self.list {
                diff(&self.hub, old, &list);
            }
            self.list = Some(list);
        }
        for image in read.new {
            self.watches.insert(
                image.head.id.clone(),
                Watch {
                    hub: Arc::new(Hub::new(self.capacity)),
                    image,
                    users: Weak::new(),
                },
            );
        }
        for id in read.gone {
            if let Some(watch) = self.watches.remove(&id) {
                changes.forget_session(&id);
                watch.hub.reset();
            }
        }
        for head in read.heads {
            if let Some(watch) = self.watches.get_mut(&head.id) {
                watch.head(head);
            }
        }
        let flushed = !read.streams.is_empty();
        for (image, entries) in read.streams {
            let id = &image.head.id;
            let Some(watch) = self.watches.get_mut(id) else {
                continue;
            };
            if entries.lost {
                watch.hub.reset();
            } else {
                watch.head(image.head.clone());
                for (entry, _) in entries.rows.into_values() {
                    watch.hub.publish(&PushData::Agent(
                        id.clone(),
                        SessionChange::Entry {
                            entry: Box::new(entry),
                        },
                    ));
                }
            }
            watch.image = image;
        }
        if flushed {
            self.next_flush = Instant::now() + INTERVAL;
        }
    }
}

impl Watch {
    fn head(&mut self, head: SessionBrief) {
        if self.image.head != head {
            self.hub.publish(&PushData::Agent(
                head.id.clone(),
                SessionChange::Head {
                    session: Box::new(head.clone()),
                },
            ));
            self.image.head = head;
        }
    }
}

fn rows(list: &AgentList) -> impl DoubleEndedIterator<Item = &SessionBrief> {
    list.current.iter().chain(&list.earlier)
}

fn diff(hub: &Hub, old: &AgentList, next: &AgentList) {
    // The wire has no push for the count or the page boundary.
    if old.current_more != next.current_more || old.next != next.next {
        hub.reset();
        return;
    }
    let mut previous: HashMap<_, _> = rows(old).map(|b| (&b.id, b)).collect();
    for row in rows(next).rev() {
        if previous.remove(&row.id) != Some(row) {
            hub.publish(&PushData::Agents(AgentsChange::Changed {
                session: Box::new(row.clone()),
            }));
        }
    }
    for id in previous.into_keys() {
        hub.publish(&PushData::Agents(AgentsChange::Removed { id: id.clone() }));
    }
}
