//! The Hat groups evidence. Only the user can create or merge a workstream.
use super::*;
use crate::event;
use std::collections::{BTreeMap, BTreeSet};
use workspace::{current, stale, text};

impl State {
    pub(super) fn routing_context(&self, input: &mut AgentInput) {
        // Only show open workstream suggestions. Never expose action drafts,
        // destinations, or provider metadata to the sorter.
        input.pending_streams = self
            .proposals
            .iter()
            .rev()
            .filter_map(|p| {
                let key = p.pending_stream_key()?;
                let snippets = p
                    .events
                    .iter()
                    .rev()
                    .take(3)
                    .filter_map(|id| self.event(*id))
                    .map(event::snippet)
                    .collect();
                Some(PendingStream {
                    key,
                    title: p.body.chars().take(200).collect(),
                    snippets,
                })
            })
            .take(64)
            .collect();
        input.corrections = self
            .events
            .iter()
            .rev()
            .filter(|e| {
                !e.removed_links.is_empty()
                    && input.events.iter().any(|other| {
                        other.connection == e.connection
                            && other.data.scope == e.data.scope
                            && other.id != e.id
                    })
            })
            .take(12)
            .map(|e| Correction {
                source: e.source,
                title: event::headline(e).chars().take(200).collect(),
                removed: e.removed_links.clone(),
                links: e.links.clone(),
            })
            .collect();
        input.linked = self.items();
        input.started = self.starts();
    }

    /// The words that the person began an active workstream with. A new one has nothing else.
    fn starts(&self) -> BTreeMap<Id, String> {
        let mut first = BTreeMap::new();
        for m in &self.messages {
            first.entry(m.stream).or_insert(m);
        }
        let active = self.streams.iter().rev().filter(|w| !w.archived).take(80);
        let texts = active.filter_map(|w| {
            let m = first.get(&w.id).filter(|m| m.author == "You")?;
            Some((w.id, event::line(&m.text, 200)))
        });
        texts.collect()
    }

    /// What each active workstream is about: its latest items. They let the sorter recognize
    /// news about them, whatever the workstream is called.
    fn items(&self) -> BTreeMap<Id, Vec<serde_json::Value>> {
        let active = self.streams.iter().filter(|w| !w.archived);
        let mut places: BTreeMap<_, _> = active.map(|w| (w.id, None)).collect();
        let mut streams = vec![]; // the most recently active one first
        for e in self.events.iter().rev() {
            for id in &e.links {
                if let Some(place) = places.get_mut(id) {
                    let at = *place.get_or_insert_with(|| {
                        streams.push((*id, vec![]));
                        streams.len() - 1
                    });
                    event::add_item(&mut streams[at].1, e);
                }
            }
        }
        // With many workstreams each gets its newest item before any gets a second one.
        let mut room = 48 * 1024;
        let mut items = BTreeMap::<_, Vec<_>>::new();
        for n in 0..8 {
            for (id, list) in &streams {
                let Some(item) = list.get(n) else { continue };
                let size = event::size(item) + 1;
                if size <= room {
                    room -= size;
                    items.entry(*id).or_default().push(item.clone());
                }
            }
        }
        items
    }

    pub(super) fn resort(&mut self, event: Id, revision: u64) -> Result<(), String> {
        current(!self.proposals.iter().any(|p| {
            p.change == Change::Create && p.status == Status::Pending && p.events.contains(&event)
        }))?;
        let e = self
            .events
            .iter_mut()
            .find(|e| e.id == event && e.revision == revision && e.links.is_empty() && !e.pending)
            .ok_or("Event changed. Review the current links.")?;
        e.pending = true;
        e.revision += 1;
        self.correct_log(event);
        for p in &mut self.proposals {
            if matches!(p.change, Change::Route(_)) && p.events.contains(&event) {
                stale(p, "Event returned to the Sorting Hat");
            }
        }
        Ok(())
    }

    // Keep the shared proposal and its chat reference in sync. Any change
    // to the evidence requires a fresh review, even when the name is unchanged.
    fn update_evidence(&mut self, i: usize, ids: Vec<Id>) {
        let p = &mut self.proposals[i];
        p.events = ids;
        p.revision += 1;
        p.target = self
            .events
            .iter()
            .find(|e| e.id == p.events[0])
            .map(event::headline)
            .unwrap_or_default();
        if let Some(m) = self.messages.iter_mut().find(|m| m.proposal == Some(p.id)) {
            m.events.clone_from(&p.events);
        }
    }

    pub(super) fn detach_from_suggestion(&mut self, event: Id) {
        for i in 0..self.proposals.len() {
            let p = &self.proposals[i];
            if p.change != Change::Create
                || p.status != Status::Pending
                || !p.events.contains(&event)
            {
                continue;
            }
            if p.events.len() == 1 {
                stale(&mut self.proposals[i], "Event reassigned");
            } else {
                let ids = p.events.iter().copied().filter(|id| *id != event).collect();
                self.update_evidence(i, ids);
            }
        }
    }

    pub(super) fn merge(&mut self, id: Id, revision: u64, stream: Id) -> Result<(), String> {
        let i = self
            .proposals
            .iter()
            .position(|p| {
                p.id == id
                    && p.revision == revision
                    && p.change == Change::Create
                    && p.status == Status::Pending
            })
            .ok_or("This proposal changed. Check the updated version.")?;
        let target = self
            .stream(stream)
            .filter(|s| stream != 0 && !s.archived)
            .ok_or("Choose an active workstream.")?;
        let note = format!("Merged into “{}”.", target.name);
        self.resolve_stream(i, stream)?;
        let p = &mut self.proposals[i];
        p.status = Status::Approved;
        p.revision += 1;
        p.note = note;
        Ok(())
    }

    pub(super) fn resolve_stream(&mut self, i: usize, stream: Id) -> Result<(), String> {
        let ids = self.proposals[i].events.clone();
        current(!ids.is_empty())?;
        for id in &ids {
            // A Splunk proposal can contain thousands of original lines.
            let pos = self
                .events
                .binary_search_by_key(id, |e| e.id)
                .map_err(|_| "Event unavailable")?;
            let e = &mut self.events[pos];
            if !e.links.is_empty() {
                return Err("This event is already assigned".into());
            }
            e.links.push(stream);
            e.removed_links.retain(|id| *id != stream);
            e.revision += 1;
            e.pending = false;
        }
        self.proposals[i].stream = stream;
        self.resolve_log_rules(self.proposals[i].id, Some(stream));
        for p in &mut self.proposals {
            if matches!(p.change, Change::Route(_)) && p.events.iter().any(|id| ids.contains(id)) {
                stale(p, "Event reassigned");
            }
        }
        self.wake(stream, ids);
        Ok(())
    }

    fn group_proposals(
        &mut self,
        groups: BTreeMap<String, Vec<usize>>,
        rows: &mut [Routing],
    ) -> Result<(), String> {
        for (key, indices) in groups {
            let ids: Vec<_> = indices.iter().map(|&i| rows[i].event).collect();
            let (id, title) = if key.starts_with("new_") {
                let &first = indices.first().ok_or("Empty routing group")?;
                let name = text(rows[first].propose.trim(), 200)?;
                let target = self
                    .event(rows[first].event)
                    .map(event::headline)
                    .ok_or("Missing routing event")?;
                let id = self.propose(Proposal {
                    events: ids,
                    target,
                    body: name.clone(),
                    change: Change::Create,
                    ..Default::default()
                });
                (id, name)
            } else {
                // The key includes the reviewed revision. Never silently
                // attach evidence to an edited or already resolved proposal.
                let i = self
                    .proposals
                    .iter()
                    .position(|p| p.pending_stream_key().as_ref() == Some(&key))
                    .ok_or(
                        "A workstream proposal changed. Sort again to use the latest proposals.",
                    )?;
                let mut all = self.proposals[i].events.clone();
                all.extend(ids);
                self.update_evidence(i, all);
                let p = &self.proposals[i];
                (p.id, p.body.clone())
            };
            for i in indices {
                rows[i].proposal = Some(id);
                rows[i].propose.clone_from(&title);
            }
        }
        Ok(())
    }

    /// Called on the transaction snapshot after model validation. A manual
    /// change during inference takes precedence over that event's verdict.
    pub(super) fn apply_routing(
        &mut self,
        task: &Task,
        decisions: Vec<Routing>,
    ) -> Result<(), String> {
        let cached = task.role == "Cached logs";
        let automatic = task.role == "Sort" || cached;
        let wanted: BTreeSet<_> = task.events.iter().copied().collect();
        let mut changed = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut rows = vec![];
        let mut wakes = BTreeMap::<Id, Vec<Id>>::new();
        let mut groups = BTreeMap::<String, Vec<usize>>::new();
        for mut r in decisions {
            if !wanted.contains(&r.event) || !seen.insert(r.event) {
                return Err("Invalid or repeated routing decision".into());
            }
            let Some(event) = crate::splunk::event(&self.events, r.event) else {
                continue;
            };
            if event.revision != r.event_revision || (automatic && !event.pending) {
                if let Some(id) = r.log_group {
                    changed.insert(id);
                }
                continue;
            }
            r.event_revision = 0;
            r.proposal = None;
            r.links.sort_unstable();
            r.links.dedup();
            current(
                r.links.iter().all(|id| *id != 0 && self.active(*id))
                    && (r.links.is_empty() || r.proposal_key.is_empty()),
            )?;
            if !r.proposal_key.is_empty() {
                if !event.links.is_empty()
                    || self.proposals.iter().any(|p| {
                        p.change == Change::Create
                            && p.status == Status::Pending
                            && p.events.contains(&r.event)
                    })
                {
                    continue;
                }
                groups
                    .entry(std::mem::take(&mut r.proposal_key))
                    .or_default()
                    .push(rows.len());
            } else if !automatic {
                if !r.links.is_empty() {
                    let names: Vec<_> = r
                        .links
                        .iter()
                        .filter_map(|id| self.stream(*id))
                        .map(|s| s.name.as_str())
                        .collect();
                    self.propose(Proposal {
                        body: format!("Link to {}\n{}", names.join(", "), r.reason),
                        change: Change::Route(r.links),
                        events: vec![r.event],
                        base: event.revision,
                        target: event::headline(event),
                        ..Default::default()
                    });
                }
                continue;
            } else {
                let count = r.links.len();
                r.links.retain(|id| !event.removed_links.contains(id));
                if count != r.links.len() {
                    r.reason = if r.links.is_empty() {
                        "Previously unlinked. No other matching workstream.".into()
                    } else {
                        "Kept matching workstreams and excluded previously removed links.".into()
                    };
                }
                for &stream in &r.links {
                    wakes.entry(stream).or_default().push(r.event);
                }
            }
            rows.push(r);
        }
        if automatic
            && task
                .events
                .iter()
                .any(|id| !seen.contains(id) && self.event(*id).is_some_and(|e| e.pending))
        {
            return Err("The Hat did not return a decision for each event.".into());
        }
        self.group_proposals(groups, &mut rows)?;
        let at = now();
        self.learn_logs(&mut rows, &changed, at);
        for r in &rows {
            let i = self
                .events
                .binary_search_by_key(&r.event, |e| e.id)
                .map_err(|_| "Missing routing event")?;
            let e = &mut self.events[i];
            e.pending = false;
            e.revision += 1;
            e.links.clone_from(&r.links);
            for p in &mut self.proposals {
                if matches!(p.change, Change::Route(_)) && p.events.contains(&r.event) {
                    stale(p, "Event sorted");
                }
            }
        }
        for (stream, events) in wakes {
            self.wake(stream, events);
        }
        if automatic && !rows.is_empty() {
            let id = self.id();
            self.batches.push(Batch {
                id,
                at,
                cached,
                decisions: rows,
            });
        }
        Ok(())
    }
}
