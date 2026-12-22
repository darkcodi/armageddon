//! Splunk templates are scoped to one connection, watch and set of log metadata.
//! Only summaries and selected examples go to the model. Every delivery retains
//! its own id, revision, links, and review history in the local workspace.
pub(crate) mod cluster;
use crate::domain::*;
use crate::schedule::LIMIT;
pub(crate) use cluster::NormalizedEvent as Pattern;
use cluster::{DrainClusterer, extract_sample_host, normalize_event};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub id: Id,
    pub pattern: Pattern,
    pub links: Vec<Id>,
    pub proposal: Option<Id>,
    pub last_hit: Time,
    pub hits: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Wake {
    pub id: Id, // workstream
    pub waiting: Vec<Id>,
    pub due: Option<Time>,
    pub recent: Vec<(Pattern, Time, usize)>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Group {
    pub template: String,
    pub watch: String,
    pub omitted_count: usize,
    pub occurrences: usize,
    pub first_at: Time,
    pub last_at: Time,
    pub sample_hosts: Vec<String>,
    pub samples: Vec<Id>,
    #[serde(skip)]
    pub members: Vec<(Id, u64)>,
    #[serde(skip)]
    pub pattern: Pattern,
}

pub struct Plan<'a> {
    pub selected: Vec<&'a Event>,
    pub groups: Vec<Group>,
    pub capped: bool,
}

const PER_WATCH: usize = 10;
const MAX_SIBLINGS: usize = 5000;
const MAX_HOSTS: usize = 5;
const MAX_SAMPLES: usize = 3;
const WAKE_LIMIT: usize = 15;

/// Only log lines can share a decision. Every fired alert and exceeded limit
/// needs its own. Events from before the bridge protocol have no kind, and
/// all of them were log lines.
pub fn is_log(e: &Event) -> bool {
    e.source == Source::Splunk
        && e.data.target["v1"]["kind"]
            .as_str()
            .is_none_or(|kind| kind == "query.result")
}

/// Sort capacity is measured in decisions. A manually returned delivery has
/// its own correction history and must receive an independent verdict.
pub fn plan<'a>(events: impl Iterator<Item = &'a Event>, sort: bool) -> Plan<'a> {
    let mut selected = Vec::new();
    let mut clusters = DrainClusterer::<Vec<&Event>>::new();
    let mut per_watch = BTreeMap::new();
    let mut capped = false;
    for e in events {
        if !is_log(e) || (sort && (e.revision != 1 || !e.removed_links.is_empty())) {
            if sort && selected.len() >= LIMIT {
                break;
            }
            selected.push(e);
            continue;
        }
        let norm = normalize_event(e);
        if let Some((idx, _)) = clusters.match_existing(&norm)
            && let Some(cluster) = clusters.get_mut(idx)
        {
            let members = &mut cluster.payload;
            if sort && members.len() > MAX_SIBLINGS {
                capped = true;
                break;
            }
            members.push(e);
            continue;
        }
        if sort {
            if selected.len() >= LIMIT {
                break;
            }
            let count = per_watch.entry((e.connection, &e.data.scope)).or_insert(0);
            if *count >= PER_WATCH {
                capped = true;
                break;
            }
            *count += 1;
            selected.push(e);
        }
        clusters.seed(norm.bucket, norm.tokens, vec![e]);
    }
    if !sort && selected.len() > LIMIT {
        // By time: Splunk lists the newest alert first, so that one has the lowest ID.
        selected.sort_by_key(|e| (e.data.at, e.id));
        selected.drain(..selected.len() - LIMIT);
    }
    let mut groups = Vec::new();
    for cluster in clusters.clusters() {
        let mut entries = cluster.payload.clone();
        let Some(first) = entries.first() else {
            continue;
        };
        let (mut first_at, mut last_at) = (first.data.at, first.data.at);
        let mut sample_hosts = Vec::new();
        for e in &entries {
            first_at = first_at.min(e.data.at);
            last_at = last_at.max(e.data.at);
            if sample_hosts.len() < MAX_HOSTS
                && let Some(host) = extract_sample_host(e)
                && !sample_hosts.contains(&host)
            {
                sample_hosts.push(host);
            }
        }
        let mut samples = vec![];
        if sort {
            samples.push(first.id);
        } else {
            entries.sort_by_key(|e| (e.data.at, e.id));
            let want = MAX_SAMPLES
                .min(WAKE_LIMIT.saturating_sub(selected.len()))
                .min(entries.len());
            if want > 0 {
                let first = if want == 1 { entries.len() - 1 } else { 0 };
                let mut keep = |e: &'a Event| {
                    samples.push(e.id);
                    selected.push(e);
                };
                keep(entries[first]);
                for &e in &entries[entries.len() + 1 - want..] {
                    keep(e)
                }
            }
        }
        groups.push(Group {
            pattern: Pattern {
                bucket: cluster.bucket.clone(),
                tokens: cluster.tokens.clone(),
            },
            template: cluster.template(),
            watch: cluster
                .bucket
                .subject
                .split('=')
                .next()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect(),
            omitted_count: entries.len() - samples.len(),
            occurrences: entries.len(),
            samples,
            sample_hosts,
            first_at,
            last_at,
            members: entries.into_iter().map(|e| (e.id, e.revision)).collect(),
        });
    }
    Plan {
        selected,
        groups,
        capped,
    }
}

impl Plan<'_> {
    pub fn ids(&self) -> Vec<Id> {
        let mut ids: Vec<_> = self.selected.iter().map(|e| e.id).collect();
        for group in &self.groups {
            ids.extend(group.members.iter().skip(1).map(|m| m.0));
        }
        ids.sort_unstable();
        ids
    }
}

/// Expand only after the runtime has checked one verdict per representative.
/// The model can never supply sibling ids or learn routes for another watch.
pub fn expand(groups: Vec<Group>, decisions: &mut Vec<Routing>) {
    if groups.is_empty() {
        return;
    }
    let mut by_id: BTreeMap<_, _> = groups.into_iter().map(|g| (g.members[0].0, g)).collect();
    for mut row in std::mem::take(decisions) {
        let Some(group) = by_id.remove(&row.event) else {
            decisions.push(row);
            continue;
        };
        row.log_group = Some(row.event);
        for (id, revision) in group.members.iter().skip(1) {
            decisions.push(Routing {
                event: *id,
                event_revision: *revision,
                ..row.clone()
            });
        }
        row.learned = Some(Box::new(group.pattern));
        decisions.push(row);
    }
    decisions.sort_by_key(|r| r.event);
}

// Workspace records are appended in id order and loaded with ORDER BY id.
// Avoid scanning the entire event archive once per sibling in a burst.
pub fn event(events: &[Event], id: Id) -> Option<&Event> {
    events
        .binary_search_by_key(&id, |e| e.id)
        .ok()
        .map(|i| &events[i])
}
