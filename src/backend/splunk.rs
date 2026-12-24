//! Durable Splunk routing and per-workstream wake cooldowns. Changes are
//! committed with the original events, decisions, proposals and Lead jobs.
use super::*;
use crate::schedule::LIMIT;
use crate::splunk::{
    self, Pattern, Rule, Wake,
    cluster::{DrainClusterer, normalize_event},
};
use std::collections::{BTreeMap, BTreeSet};

const RULE_TTL: Time = 24 * 3600;
const RULE_LIMIT: usize = 2000;
const COOLDOWN: Time = 180;

fn index(rules: &[Rule], at: Time) -> DrainClusterer<usize> {
    let mut tree = DrainClusterer::new();
    for (i, r) in rules.iter().enumerate().rev() {
        if r.last_hit.saturating_add(RULE_TTL) > at {
            tree.seed(r.pattern.bucket.clone(), r.pattern.tokens.clone(), i);
        }
    }
    tree
}

/// The patterns that a Lead has heard of just now: when, and how many lines there were.
fn recent(w: &mut Wake, at: Time) -> DrainClusterer<(Time, usize)> {
    w.recent
        .retain(|(_, t, _)| *t <= at && t.saturating_add(COOLDOWN) > at);
    let mut recent = DrainClusterer::new();
    for (pattern, t, n) in &w.recent {
        recent.seed(pattern.bucket.clone(), pattern.tokens.clone(), (*t, *n));
    }
    recent
}
fn remember(
    w: &mut Wake,
    recent: &mut DrainClusterer<(Time, usize)>,
    groups: &[splunk::Group],
    at: Time,
) {
    for g in groups {
        let (idx, inserted, _) = recent.match_or_insert(&g.pattern, || (at, g.occurrences));
        if !inserted && let Some(cluster) = recent.get_mut(idx) {
            cluster.payload = (at, g.occurrences);
        }
    }
    w.recent = recent
        .clusters()
        .iter()
        .map(|c| {
            (
                Pattern {
                    bucket: c.bucket.clone(),
                    tokens: c.tokens.clone(),
                },
                c.payload.0,
                c.payload.1,
            )
        })
        .collect();
}

impl State {
    pub(super) fn learn_logs(&mut self, rows: &mut [Routing], changed: &BTreeSet<Id>, at: Time) {
        if !rows.iter().any(|r| r.learned.is_some()) {
            return;
        }
        self.log_rules
            .retain(|r| r.last_hit.saturating_add(RULE_TTL) > at);
        for i in 0..rows.len() {
            let Some(pattern) = rows[i].learned.take() else {
                continue;
            };
            let row = &rows[i];
            if changed.contains(&row.event) {
                continue;
            }
            let hits = rows
                .iter()
                .filter(|r| r.log_group == Some(row.event))
                .count();
            let id = self.id();
            self.log_rules.push(Rule {
                id,
                pattern: *pattern,
                links: row.links.clone(),
                proposal: row.proposal,
                last_hit: at,
                hits,
            });
        }
        if self.log_rules.len() > RULE_LIMIT {
            let mut newest: Vec<_> = self.log_rules.iter().map(|r| (r.last_hit, r.id)).collect();
            newest.sort_unstable();
            let oldest = newest[newest.len() - RULE_LIMIT];
            self.log_rules.retain(|r| (r.last_hit, r.id) >= oldest);
        }
    }

    /// An explicit move updates a learned template. Returning an event
    /// for sorting always bypasses cache lookup, even for a previous skip.
    pub(super) fn correct_log(&mut self, event: Id) {
        let Some(e) = self.event(event).filter(|e| splunk::is_log(e)) else {
            return;
        };
        let links = e.links.clone();
        let at = now();
        let mut tree = index(&self.log_rules, at);
        if let Some((idx, _)) = tree.match_existing(&normalize_event(e))
            && let Some(cluster) = tree.get(idx)
        {
            let i = cluster.payload;
            if e.links.is_empty() || e.pending {
                self.log_rules.remove(i);
            } else {
                let r = &mut self.log_rules[i];
                r.links.clone_from(&links);
                r.proposal = None;
                r.last_hit = at;
            }
        }
        if self.log_wakes.iter().any(|w| w.waiting.contains(&event)) {
            for w in &mut self.log_wakes {
                if !links.contains(&w.id) {
                    w.waiting.retain(|id| *id != event);
                }
                if w.waiting.is_empty() {
                    w.due = None
                }
            }
        }
    }

    pub(super) fn archive_log_rules(&mut self, stream: Id) {
        if self.log_rules.iter().any(|r| r.links.contains(&stream)) {
            self.log_rules.retain_mut(|r| {
                if !r.links.contains(&stream) {
                    return true;
                }
                r.links.retain(|id| *id != stream);
                !r.links.is_empty()
            });
        }
    }

    pub(super) fn resolve_log_rules(&mut self, id: Id, stream: Option<Id>) {
        if self.log_rules.iter().any(|r| r.proposal == Some(id)) {
            for r in &mut self.log_rules {
                if r.proposal == Some(id) {
                    r.links = stream.into_iter().collect();
                    r.proposal = None;
                    r.last_hit = now();
                }
            }
        }
    }

    pub(super) fn cached_logs(&mut self, at: Time) -> Result<bool, String> {
        if self.setup.holding
            || self.log_rules.is_empty()
            || self
                .tasks
                .iter()
                .any(|t| t.role == "Sort" && !terminal(&t.status))
        {
            return Ok(false);
        }
        let mut pending = self
            .events
            .iter()
            .filter(|e| {
                e.pending
                    && splunk::is_log(e)
                    && e.revision == 1
                    && e.links.is_empty()
                    && e.removed_links.is_empty()
            })
            .peekable();
        if pending.peek().is_none() {
            return Ok(false);
        }
        let mut tree = index(&self.log_rules, at);
        let mut matches = BTreeMap::<usize, Vec<(Id, u64)>>::new();
        for e in pending {
            if let Some((idx, _)) = tree.match_existing(&normalize_event(e)) {
                matches.entry(idx).or_default().push((e.id, e.revision));
            }
        }
        let mut decisions = vec![];
        for (idx, members) in matches {
            let cluster = tree.get(idx).ok_or("Missing Splunk log pattern")?;
            let rule = &self.log_rules[cluster.payload];
            let links: Vec<_> = rule
                .links
                .iter()
                .copied()
                .filter(|&id| id != 0 && self.active(id))
                .collect();
            if !rule.links.is_empty() && links.is_empty() {
                continue;
            }
            let key = if let Some(id) = rule.proposal {
                let Some(key) = self.proposal(id).and_then(Proposal::pending_stream_key) else {
                    continue;
                };
                key
            } else {
                String::new()
            };
            let rule = &mut self.log_rules[cluster.payload];
            rule.pattern.tokens.clone_from(&cluster.tokens);
            rule.hits = rule.hits.saturating_add(members.len());
            rule.last_hit = at;
            let reason = "Reused the previous decision for this Splunk log pattern.".to_owned();
            let group = members[0].0;
            for (event, event_revision) in members {
                decisions.push(Routing {
                    event,
                    event_revision,
                    links: links.clone(),
                    proposal_key: key.clone(),
                    reason: reason.clone(),
                    log_group: Some(group),
                    ..Default::default()
                });
            }
        }
        if decisions.is_empty() {
            return Ok(false);
        }
        decisions.sort_by_key(|r| r.event);
        let task = Task {
            role: "Cached logs".into(),
            events: decisions.iter().map(|r| r.event).collect(),
            ..Default::default()
        };
        self.apply_routing(&task, decisions)?;
        Ok(true)
    }

    /// Never defer a non-log event. Accumulate repeats until the first
    /// expiry, a novel template or a 10x spike of at least 50 lines.
    pub(super) fn log_wake(&mut self, stream: Id, mut ids: Vec<Id>, at: Time) {
        let i = match self.log_wakes.binary_search_by_key(&stream, |w| w.id) {
            Ok(i) => i,
            Err(i) => {
                self.log_wakes.insert(
                    i,
                    Wake {
                        id: stream,
                        ..Default::default()
                    },
                );
                i
            }
        };
        let w = &mut self.log_wakes[i];
        w.waiting.append(&mut ids);
        w.waiting.sort_unstable();
        w.waiting.dedup();
        let logs = splunk::plan(
            w.waiting
                .iter()
                .filter_map(|&id| splunk::event(&self.events, id))
                .filter(|e| e.links.contains(&stream)),
            false,
        );
        let mut recent = recent(w, at);
        let mut deliver =
            logs.groups.is_empty() || logs.selected.iter().any(|e| !splunk::is_log(e));
        let mut due = Time::MAX;
        for g in &logs.groups {
            let Some(cluster) = recent
                .match_existing(&g.pattern)
                .and_then(|(idx, _)| recent.get(idx))
            else {
                deliver = true;
                break;
            };
            let (last, count) = cluster.payload;
            if g.occurrences >= 50.max(count.saturating_mul(10)) {
                deliver = true;
                break;
            }
            due = due.min(last + COOLDOWN);
        }
        if !deliver {
            w.due = Some(due);
            return;
        }
        remember(w, &mut recent, &logs.groups, at);
        w.due = None;
        let mut ids = std::mem::take(&mut w.waiting);
        ids.retain(|&id| {
            splunk::event(&self.events, id).is_some_and(|e| e.links.contains(&stream))
        });
        if ids.is_empty() {
            return;
        }
        self.message(stream, "Wake", String::new(), ids.clone(), None);
        let mut prompt = "Review the new linked activity. Splunk log groups include counts, time ranges, sample hosts and representative event IDs. Report anything that needs attention.".to_owned();
        let others = ids
            .iter()
            .filter(|&&id| splunk::event(&self.events, id).is_some_and(|e| !splunk::is_log(e)))
            .count();
        if others > LIMIT {
            prompt.push_str(&format!(
                " Besides the logs you have the last {LIMIT} of {others} linked events."
            ));
        }
        let recheck = self.to_review(stream, &ids);
        let task = self.queue(stream, "Lead", prompt, ids);
        task.log_wake = true;
        task.recheck = recheck;
    }

    /// The Lead hears of these lines in another way. More of the same wait as after any wake.
    pub(super) fn logs_told(&mut self, stream: Id, ids: &[Id], at: Time) {
        let events = ids.iter().filter_map(|&id| splunk::event(&self.events, id));
        let logs = splunk::plan(events.filter(|e| splunk::is_log(e)), false).groups;
        if logs.is_empty() {
            return;
        }
        let i = self.log_wakes.partition_point(|w| w.id < stream);
        if self.log_wakes.get(i).is_none_or(|w| w.id != stream) {
            self.log_wakes.insert(
                i,
                Wake {
                    id: stream,
                    ..Default::default()
                },
            );
        }
        let w = &mut self.log_wakes[i];
        let mut recent = recent(w, at);
        remember(w, &mut recent, &logs, at);
    }

    pub(super) fn flush_logs(&mut self, at: Time) {
        let due: Vec<_> = self
            .log_wakes
            .iter()
            .filter(|w| w.due.is_some_and(|d| d <= at))
            .map(|w| w.id)
            .collect();
        for stream in due {
            if self.active(stream) {
                self.log_wake(stream, vec![], at)
            } else {
                self.log_wakes.retain(|w| w.id != stream)
            }
        }
    }
}

#[cfg(test)]
mod tests;
