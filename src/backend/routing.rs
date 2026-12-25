//! The Hat groups evidence. Only the user can create or merge a workstream.
use super::*;
use crate::event;
use std::collections::{BTreeMap, BTreeSet};
use workspace::{current, stale, text};

impl State {
    pub(super) fn routing_context(&self, input: &mut AgentInput) {
        let names: BTreeSet<_> = input.events.iter().flat_map(event::names).collect();
        let include_events = input.role != "Sort";
        // Only show open workstream suggestions, never action drafts.
        input.pending_streams = self
            .proposals
            .iter()
            .rev()
            .filter_map(|p| {
                let key = p.pending_stream_key()?;
                let events = p.events.iter().rev();
                let events = events.filter_map(|&id| crate::splunk::event(&self.events, id));
                let mut events: Vec<_> = events.collect();
                events.sort_by_key(|e| std::cmp::Reverse(event::nearness(e, &names)));
                let snippets = events.into_iter().take(3).map(event::snippet).collect();
                let (event_ids, total_events) = if include_events {
                    const MAX_SHOWN: usize = 64;
                    let total = p.events.len();
                    let ids = p.events.iter().copied().take(MAX_SHOWN).collect();
                    (ids, if total > MAX_SHOWN { total } else { 0 })
                } else {
                    (vec![], 0)
                };
                Some(PendingStream {
                    key,
                    title: p.body.chars().take(200).collect(),
                    group: p.group().into(),
                    snippets,
                    events: event_ids,
                    total_events,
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
        input.linked = self.items(&names);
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

    /// What each active workstream is about: the items that the new events are about or name, then
    /// those that name one of them, and then its latest. They let the sorter recognize news about
    /// them, whatever the workstream is called.
    fn items(&self, names: &BTreeSet<&str>) -> BTreeMap<Id, Vec<serde_json::Value>> {
        let active = self.streams.iter().filter(|w| !w.archived);
        let mut places: BTreeMap<_, _> = active.map(|w| (w.id, None)).collect();
        let linked = self.newest_events().into_iter();
        let linked = linked.filter(|e| !e.links.is_empty());
        let linked: Vec<_> = linked.map(|e| (event::nearness(e, names), e)).collect();
        let mut streams = vec![];
        for close in [2, 1, 0] {
            for (_, e) in linked.iter().filter(|(near, _)| *near == close) {
                for id in &e.links {
                    if let Some(place) = places.get_mut(id) {
                        let at = *place.get_or_insert_with(|| {
                            streams.push((*id, vec![], 0));
                            streams.len() - 1
                        });
                        let (_, items, related) = &mut streams[at];
                        event::add_item(items, e, names);
                        if close > 0 {
                            *related = items.len();
                        }
                    }
                }
            }
        }
        // With many workstreams the related items come first. Then each gets its newest one before
        // any gets a second.
        let mut order = vec![];
        for (at, (_, items, related)) in streams.iter().enumerate() {
            order.extend((0..items.len()).map(|n| (n >= *related, n, at)));
        }
        order.sort_unstable();
        let mut room = 48 * 1024;
        let mut items = BTreeMap::<_, Vec<_>>::new();
        for (_, n, at) in order {
            let (id, list, _) = &streams[at];
            let item = list[n].row();
            let size = event::size(&item) + 1;
            if size <= room {
                room -= size;
                items.entry(*id).or_default().push(item);
            }
        }
        items
    }

    pub(super) fn resort(&mut self, event: Id, revision: u64) -> Result<(), String> {
        current(!self.proposals.iter().any(|p| {
            p.change == Change::Create && p.status == Status::Pending && p.events.contains(&event)
        }))?;
        let e = self
            .event_mut(event)
            .filter(|e| e.revision == revision && e.links.is_empty() && !e.pending);
        let e = e.ok_or("Event changed. Review the current links.")?;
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

    /// What Armageddon has sent comes back as the person's own activity. It belongs to the
    /// workstream that sent it, whose Lead knows about it. Waking the Lead for it could go on
    /// forever where actions need no approval. True if there was any.
    pub(super) fn settle_sent(&mut self) -> bool {
        let own = |e: &&Event| e.pending && e.data.target["own"] == true;
        let settled: Vec<_> = self
            .events
            .iter()
            .filter(own)
            .filter_map(|e| {
                let sender = self.proposals.iter().rev().find(|p| {
                    p.stream != 0
                        && self.active(p.stream)
                        && !e.removed_links.contains(&p.stream)
                        && created(p, e)
                })?;
                Some((e.id, sender.stream))
            })
            .collect();
        for &(id, stream) in &settled {
            if let Some(e) = self.event_mut(id) {
                e.pending = false;
                e.revision += 1;
                e.links = vec![stream];
            }
            for p in &mut self.proposals {
                if matches!(p.change, Change::Route(_)) && p.events.contains(&id) {
                    stale(p, "Event sorted");
                }
            }
        }
        !settled.is_empty()
    }

    // Keep the shared proposal and its chat reference in sync. Any change
    // to the evidence requires a fresh review, even when the name is unchanged.
    pub(super) fn update_evidence(&mut self, i: usize, ids: Vec<Id>) {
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
        self.detach_from_other_suggestions(event, None);
    }

    fn detach_from_other_suggestions(&mut self, event: Id, keep_id: Option<Id>) {
        for i in 0..self.proposals.len() {
            let p = &self.proposals[i];
            if p.change != Change::Create
                || p.status != Status::Pending
                || Some(p.id) == keep_id
                || !p.events.contains(&event)
            {
                continue;
            }
            if p.events.len() == 1 {
                let id = p.id;
                stale(&mut self.proposals[i], "Event reassigned");
                self.resolve_log_rules(id, None);
            } else {
                let ids = p.events.iter().copied().filter(|id| *id != event).collect();
                self.update_evidence(i, ids);
            }
        }
    }

    fn find_pending_create(&self, key: &str) -> Result<usize, String> {
        self.proposals
            .iter()
            .position(|p| p.pending_stream_key().as_deref() == Some(key))
            .ok_or_else(|| {
                "That workstream proposal changed or is no longer pending. Check the latest pending_streams."
                    .into()
            })
    }

    pub(super) fn withdraw_workstream_proposal(
        &mut self,
        key: &str,
        reason: &str,
    ) -> Result<Id, String> {
        let reason = text(reason, 500)?;
        let i = self.find_pending_create(key)?;
        let id = self.proposals[i].id;
        let p = &mut self.proposals[i];
        p.note = format!("Withdrawn by The Sorting Hat · {reason}");
        p.status = Status::Withdrawn;
        p.revision += 1;
        self.resolve_log_rules(id, None);
        Ok(id)
    }

    pub(super) fn update_workstream_proposal(
        &mut self,
        key: &str,
        title: Option<&str>,
        group: Option<&str>,
        add_events: &[Id],
        remove_events: &[Id],
        reason: &str,
    ) -> Result<(Id, Option<String>, bool), String> {
        let reason = text(reason, 500)?;
        if title.is_none() && group.is_none() && add_events.is_empty() && remove_events.is_empty() {
            return Err("Specify a new title, a group, events to add, or events to remove.".into());
        }
        let i = self.find_pending_create(key)?;
        let new_title = title.map(|t| text(t.trim(), 200)).transpose()?;
        let new_group = group.map(crate::domain::group_name).transpose()?;
        let remove_set: BTreeSet<Id> = remove_events.iter().copied().collect();
        for &id in add_events {
            if remove_set.contains(&id) {
                return Err(format!(
                    "Event #{id} cannot be both added and removed in the same update."
                ));
            }
            let e = self
                .event(id)
                .ok_or_else(|| format!("Event #{id} is unavailable."))?;
            if !e.links.is_empty() {
                return Err(format!(
                    "Event #{id} is already linked to a workstream. Propose unlinking it first."
                ));
            }
        }
        for &id in &remove_set {
            if !self.proposals[i].events.contains(&id) {
                return Err(format!("Event #{id} is not in that workstream proposal."));
            }
        }
        let target_id = self.proposals[i].id;
        for &id in add_events {
            if !self.proposals[i].events.contains(&id) {
                self.detach_from_other_suggestions(id, Some(target_id));
            }
            if let Ok(pos) = self.events.binary_search_by_key(&id, |e| e.id) {
                self.events[pos].pending = false;
            }
        }
        let mut updated: Vec<Id> = self.proposals[i]
            .events
            .iter()
            .copied()
            .filter(|id| !remove_set.contains(id))
            .collect();
        for &id in add_events {
            if !updated.contains(&id) {
                updated.push(id);
            }
        }
        if updated.is_empty() {
            let p = &mut self.proposals[i];
            p.note = format!("Withdrawn by The Sorting Hat · {reason}");
            p.status = Status::Withdrawn;
            p.revision += 1;
            self.resolve_log_rules(target_id, None);
            return Ok((target_id, None, true));
        }
        if let Some(name) = new_title {
            self.proposals[i].body = name;
        }
        if let Some(group) = new_group {
            set_group(&mut self.proposals[i], group);
        }
        if updated != self.proposals[i].events {
            self.update_evidence(i, updated);
        } else {
            self.proposals[i].revision += 1;
        }
        self.proposals[i].status = Status::Pending;
        Ok((target_id, self.proposals[i].pending_stream_key(), false))
    }

    pub(super) fn merge_workstream_proposals(
        &mut self,
        target_key: &str,
        source_keys: &[String],
        title: Option<&str>,
        reason: &str,
    ) -> Result<(Id, String), String> {
        let reason = text(reason, 500)?;
        let new_title = title.map(|t| text(t.trim(), 200)).transpose()?;
        let target_i = self.find_pending_create(target_key)?;
        if source_keys.is_empty() {
            return Err("Provide at least one source proposal key to merge.".into());
        }
        let mut source_indices = vec![];
        let mut seen = BTreeSet::from([target_i]);
        for key in source_keys {
            let idx = self.find_pending_create(key)?;
            if !seen.insert(idx) {
                return Err(
                    "Proposal keys to merge must be distinct from each other and from target_key."
                        .into(),
                );
            }
            source_indices.push(idx);
        }
        let mut merged = self.proposals[target_i].events.clone();
        for &idx in &source_indices {
            for &id in &self.proposals[idx].events {
                if !merged.contains(&id) {
                    merged.push(id);
                }
            }
        }
        let final_title = new_title
            .clone()
            .unwrap_or_else(|| self.proposals[target_i].body.clone());
        let note = format!("Merged into “{final_title}” · {reason}");
        for idx in source_indices {
            let src_id = self.proposals[idx].id;
            let p = &mut self.proposals[idx];
            p.note.clone_from(&note);
            p.status = Status::Withdrawn;
            p.revision += 1;
            self.resolve_log_rules(src_id, None);
        }
        if let Some(name) = new_title {
            self.proposals[target_i].body = name;
        }
        self.update_evidence(target_i, merged);
        let p = &self.proposals[target_i];
        let new_key = p
            .pending_stream_key()
            .ok_or("Merged proposal is no longer pending.")?;
        Ok((p.id, new_key))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn hat_propose_routing(
        &mut self,
        events: &[Id],
        links: &[Id],
        remove_links: &[Id],
        propose: &str,
        group: &str,
        proposal_key: &str,
        reason: &str,
    ) -> Result<(Id, Option<String>), String> {
        let reason = text(reason, 500)?;
        let group = crate::domain::group_name(group)?;
        if events.is_empty() {
            return Err("Provide at least one event to route.".into());
        }
        let mut unique_events = vec![];
        for &id in events {
            if !unique_events.contains(&id) {
                unique_events.push(id);
            }
        }
        let mut add: Vec<Id> = links.to_vec();
        add.sort_unstable();
        add.dedup();
        let mut remove: Vec<Id> = remove_links.to_vec();
        remove.sort_unstable();
        remove.dedup();

        if !add.is_empty() || !remove.is_empty() {
            if !propose.trim().is_empty() || !proposal_key.trim().is_empty() || !group.is_empty() {
                return Err(
                    "Choose either existing workstreams (links/remove_links) or a workstream proposal (propose/proposal_key/group), not both."
                        .into(),
                );
            }
            current(
                add.iter().all(|id| *id != 0 && self.active(*id))
                    && remove.iter().all(|id| *id != 0 && self.active(*id))
                    && add.iter().all(|id| !remove.contains(id)),
            )?;
            let mut revisions = vec![];
            for &id in &unique_events {
                let e = self
                    .event(id)
                    .ok_or_else(|| format!("Event #{id} is unavailable."))?;
                for &old in &remove {
                    if !e.links.contains(&old) {
                        return Err(format!("Event #{id} is not linked to workstream #{old}."));
                    }
                }
                revisions.push(e.revision);
            }
            let first = self
                .event(unique_events[0])
                .ok_or("Missing routing event")?;
            let target = event::headline(first);
            let base = first.revision;
            let add_names: Vec<_> = add
                .iter()
                .filter_map(|id| self.stream(*id))
                .map(|s| s.name.as_str())
                .collect();
            let remove_names: Vec<_> = remove
                .iter()
                .filter_map(|id| self.stream(*id))
                .map(|s| s.name.as_str())
                .collect();
            let header = match (add_names.is_empty(), remove_names.is_empty()) {
                (false, true) => format!("Link to {}", add_names.join(", ")),
                (true, false) => format!("Unlink from {}", remove_names.join(", ")),
                (false, false) => format!(
                    "Move from {} to {}",
                    remove_names.join(", "),
                    add_names.join(", ")
                ),
                (true, true) => return Err("Missing workstream.".into()),
            };
            let id = self.propose(Proposal {
                body: format!("{header}\n{reason}"),
                change: Change::Route(add),
                events: unique_events,
                base,
                target,
                payload: serde_json::json!({"revisions": revisions, "remove": remove}),
                ..Default::default()
            });
            return Ok((id, None));
        }

        let key = proposal_key.trim();
        if !key.is_empty() && !key.starts_with("new_") {
            let group = (!group.is_empty()).then_some(group.as_str());
            let (id, new_key, _) =
                self.update_workstream_proposal(key, None, group, &unique_events, &[], &reason)?;
            return Ok((id, new_key));
        }

        let name = text(propose.trim(), 200)?;
        for &id in &unique_events {
            let e = self
                .event(id)
                .ok_or_else(|| format!("Event #{id} is unavailable."))?;
            if !e.links.is_empty() {
                return Err(format!(
                    "Event #{id} is already linked to a workstream. Propose unlinking it first."
                ));
            }
        }
        for &id in &unique_events {
            self.detach_from_suggestion(id);
            if let Ok(pos) = self.events.binary_search_by_key(&id, |e| e.id) {
                self.events[pos].pending = false;
            }
        }
        let target = self
            .event(unique_events[0])
            .map(event::headline)
            .ok_or("Missing routing event")?;
        let id = self.propose(Proposal {
            events: unique_events,
            target,
            body: name,
            change: Change::Create,
            payload: group_payload(group),
            ..Default::default()
        });
        let new_key = self.proposal(id).and_then(|p| p.pending_stream_key());
        Ok((id, new_key))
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
                    payload: group_payload(crate::domain::group_name(&rows[first].group)?),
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
                let group = indices.iter().map(|&n| rows[n].group.as_str());
                if let Some(group) = group.into_iter().find(|g| !g.trim().is_empty()) {
                    let group = crate::domain::group_name(group)?;
                    set_group(&mut self.proposals[i], group);
                }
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

/// Whether an event is the result of an action, by the action's receipt. That names a new comment
/// or message itself. For an approval or another status it only names the item, so the time has to
/// match as well.
fn created(p: &Proposal, e: &Event) -> bool {
    const CLOSE: Time = 60;
    let wire = &p.payload["wire"];
    let outcome = &wire["outcome"];
    let Some(made) = outcome["receipt"]["ref"].as_str() else {
        return false;
    };
    if !matches!(p.change, Change::Action(_)) || wire["bridge"] != e.connection {
        return false;
    }
    let kind = e.data.target["v1"]["kind"].as_str().unwrap_or_default();
    let written = kind.starts_with("message.")
        || kind.ends_with(".commented")
        || kind.ends_with(".mentioned");
    let at = || outcome["at"].as_str()?.parse::<jiff::Timestamp>().ok();
    e.data.key == made
        || !written
            && e.data.target["object"] == made
            && at().is_some_and(|at| at.as_second().abs_diff(e.data.at) <= CLOSE as u64)
}

/// What a proposal for a new workstream keeps of its group.
fn group_payload(group: String) -> serde_json::Value {
    if group.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::json!({ "group": group })
    }
}

/// The group that a new workstream will go into, or none for an empty name.
fn set_group(p: &mut Proposal, group: String) {
    if group.is_empty() {
        if let Some(payload) = p.payload.as_object_mut() {
            payload.remove("group");
        }
    } else if p.payload.is_object() {
        p.payload["group"] = group.into();
    } else {
        p.payload = group_payload(group);
    }
}
