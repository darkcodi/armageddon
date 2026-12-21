//! The intake: stored events to the Categorizer, then notifying the daemon of newly linked
//! workstreams for coalesced Lead wakes.
//!
//! Zero playbooks are evaluated here. Mechanical skips (history, tombstone, sent_by_armageddon),
//! already-linked events (Layer 0), and persisted fast-link rules (Layer 2) settle before invoking
//! the Categorizer model. Uncached template-clustered events (Splunk/log/alert streams) collapse
//! in-batch with Drain (Layer 1) before batching in [`Collector`] and calling [`categorize`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::ids::BridgeId;
use armageddon_proto::local_api::bounds::cut_text;
use armageddon_proto::local_api::ids::{WorkstreamId, WorkstreamProposalId};
use armageddon_proto::time::Timestamp;
use tokio::sync::watch;
use tokio::time::Instant;

use super::store::{
    CategorizeWrite, FastLinkRule, FastLinkRuleKind, FastLinkRuleTargetInput, FastLinkTarget,
    FastLinkWrite, IntakeStore, MAX_EVENTS_AFTER, StoreError, StoredEvent, UpsertFastLinkRule,
};
use crate::categorizer::cluster::{
    BucketKey, DrainClusterer, extract_sample_host, is_template_clustered, normalize_event,
    parse_template, subject_rule_key, template_rule_key, template_string,
};
use crate::categorizer::{
    CategorizeAction, CategorizedEvent, CategorizerConfig, CategorizerEvent, CategorizerInput,
    Collector, CollectorTiming, EventKey, MAX_EVENTS, MAX_WHY_CHARS, Ruled, Skip, categorize, rule,
};
use crate::governor::Wall;
use crate::prompt::Nonce;
use crate::runtime::Inference;

const RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);

const MAX_DISTINCT_TEMPLATES_PER_SUBJECT: usize = 10;
const MAX_COLLAPSED_SIBLINGS_PER_CLUSTER: usize = 5_000;
const MAX_SAMPLE_HOSTS: usize = 5;

/// What the Categorizer intake is made of.
pub struct IntakeParts {
    pub store: Arc<dyn IntakeStore>,
    pub inference: Arc<dyn Inference>,
    pub categorizer: CategorizerConfig,
    pub wall: Arc<dyn Wall>,
}

/// The intake's task, which ends when closed or dropped.
pub struct Intake {
    newest: watch::Sender<i64>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Intake {
    pub fn start(parts: IntakeParts) -> Self {
        Self::start_with_timing(parts, None)
    }

    pub fn start_with_timing(
        parts: IntakeParts,
        timing: Option<watch::Receiver<CollectorTiming>>,
    ) -> Self {
        let (newest, rx) = watch::channel(0);
        let task = tokio::spawn(async move {
            let mut task = Task {
                parts,
                newest: rx,
                timing,
                failing: None,
            };
            task.main().await;
        });
        Self {
            newest,
            task: tokio::sync::Mutex::new(Some(task)),
        }
    }

    pub async fn close(&self) {
        let task = self.task.lock().await.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// The store holds events up to `seq`: the intake reads on to there.
    pub fn stored(&self, seq: i64) {
        self.newest.send_if_modified(|n| {
            let newer = seq > *n;
            if newer {
                *n = seq;
            }
            newer
        });
    }
}

#[derive(Debug)]
enum Stop {
    Ended,
    Failed(String),
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        Stop::Failed(e.to_string())
    }
}

#[derive(Clone)]
struct PendingCluster {
    rep_key: EventKey,
    bridge: BridgeId,
    event_kind: String,
    subject: String,
    meta_key: String,
    siblings: Vec<(i64, StoredEvent)>,
    window_end: Timestamp,
    sample_hosts: Vec<String>,
}

#[derive(Default)]
struct Read {
    through: i64,
    seqs: Vec<i64>,
    stored: HashMap<EventKey, (i64, StoredEvent)>,
    pending_templates: DrainClusterer<PendingCluster>,
    rep_to_cluster: HashMap<EventKey, usize>,
    capped_on_subject: bool,
}

impl Read {
    fn clear_pending(&mut self) {
        self.seqs.clear();
        self.stored.clear();
        self.pending_templates = DrainClusterer::new();
        self.rep_to_cluster.clear();
        self.capped_on_subject = false;
    }

    fn remove_pending(&mut self, key: &EventKey) {
        self.stored.remove(key);
        if self.rep_to_cluster.remove(key).is_some() {
            let old = std::mem::take(&mut self.pending_templates);
            self.rep_to_cluster.clear();
            for cluster in old.clusters() {
                if &cluster.payload.rep_key == key {
                    continue;
                }
                let new_idx = self.pending_templates.seed(
                    cluster.bucket.clone(),
                    cluster.tokens.clone(),
                    cluster.payload.clone(),
                );
                self.rep_to_cluster
                    .insert(cluster.payload.rep_key.clone(), new_idx);
            }
        }
    }
}

fn linked_workstreams(se: &StoredEvent) -> Vec<WorkstreamId> {
    let mut seen: BTreeSet<WorkstreamId> = BTreeSet::new();
    let mut out: Vec<WorkstreamId> = Vec::new();
    for ws in &se.workstreams {
        if seen.insert(ws.clone()) {
            out.push(ws.clone());
        }
    }
    if let Some(ws) = &se.workstream
        && seen.insert(ws.id.clone())
    {
        out.push(ws.id.clone());
    }
    out
}

fn index_active_rules(
    rules: Vec<FastLinkRule>,
) -> (HashMap<String, FastLinkRule>, DrainClusterer<FastLinkRule>) {
    let mut subject_rules: HashMap<String, FastLinkRule> = HashMap::new();
    let mut template_rules: DrainClusterer<FastLinkRule> = DrainClusterer::new();
    for rule in rules {
        match rule.rule_kind {
            FastLinkRuleKind::Subject => {
                subject_rules.entry(rule.rule_key.clone()).or_insert(rule);
            }
            FastLinkRuleKind::Template => {
                let tokens = parse_template(&rule.template);
                if tokens.is_empty() {
                    continue;
                }
                let token_len = usize::try_from(rule.token_len)
                    .ok()
                    .filter(|&n| n == tokens.len())
                    .unwrap_or(tokens.len());
                let bucket = BucketKey {
                    bridge: rule.bridge.as_str().to_owned(),
                    kind: rule.event_kind.clone(),
                    subject: rule.subject.clone(),
                    meta_key: rule.meta_key.clone(),
                    token_len,
                };
                template_rules.seed(bucket, tokens, rule);
            }
        }
    }
    (subject_rules, template_rules)
}

fn build_fast_link_decision(
    key: EventKey,
    rule: &FastLinkRule,
    why: &str,
    allow_discard: bool,
) -> Option<(CategorizedEvent, FastLinkRuleTargetInput, Vec<WorkstreamId>)> {
    match &rule.target {
        FastLinkTarget::Workstreams(ids) => {
            if ids.is_empty() {
                return None;
            }
            let decision = CategorizedEvent {
                key,
                action: CategorizeAction::Link,
                workstream_ids: ids.iter().map(|id| id.as_str().to_owned()).collect(),
                proposal_key: None,
                proposal_title: None,
                proposal_goal: None,
                proposal_priority: None,
                proposal_folders: Vec::new(),
                why: why.to_owned(),
                fast_link_key: Some(rule.rule_key.clone()),
            };
            Some((
                decision,
                FastLinkRuleTargetInput::Workstreams(ids.clone()),
                ids.clone(),
            ))
        }
        FastLinkTarget::Proposal(pid) => {
            let decision = CategorizedEvent {
                key,
                action: CategorizeAction::ProposeWorkstream,
                workstream_ids: Vec::new(),
                proposal_key: Some(pid.as_str().to_owned()),
                proposal_title: None,
                proposal_goal: None,
                proposal_priority: None,
                proposal_folders: Vec::new(),
                why: why.to_owned(),
                fast_link_key: Some(rule.rule_key.clone()),
            };
            Some((
                decision,
                FastLinkRuleTargetInput::Proposal(pid.clone()),
                Vec::new(),
            ))
        }
        FastLinkTarget::Discard => {
            if !allow_discard {
                return None;
            }
            let decision = CategorizedEvent {
                key,
                action: CategorizeAction::Discard,
                workstream_ids: Vec::new(),
                proposal_key: None,
                proposal_title: None,
                proposal_goal: None,
                proposal_priority: None,
                proposal_folders: Vec::new(),
                why: why.to_owned(),
                fast_link_key: Some(rule.rule_key.clone()),
            };
            Some((decision, FastLinkRuleTargetInput::Discard, Vec::new()))
        }
    }
}

fn rule_target_from_decision(
    d: &CategorizedEvent,
    allow_discard: bool,
) -> Option<FastLinkRuleTargetInput> {
    match d.action {
        CategorizeAction::Link => {
            let mut seen = BTreeSet::new();
            let mut ids = Vec::new();
            for raw in &d.workstream_ids {
                if let Ok(id) = raw.parse::<WorkstreamId>()
                    && seen.insert(id.clone())
                {
                    ids.push(id);
                }
            }
            (!ids.is_empty()).then_some(FastLinkRuleTargetInput::Workstreams(ids))
        }
        CategorizeAction::ProposeWorkstream => {
            let key = d
                .proposal_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())?;
            match key.parse::<WorkstreamProposalId>() {
                Ok(pid) => Some(FastLinkRuleTargetInput::Proposal(pid)),
                Err(_) => Some(FastLinkRuleTargetInput::NewProposal {
                    temp_key: key.to_owned(),
                }),
            }
        }
        CategorizeAction::Discard => allow_discard.then_some(FastLinkRuleTargetInput::Discard),
    }
}

fn coalesce_rule_update(
    updates: &mut BTreeMap<String, UpsertFastLinkRule>,
    rule: UpsertFastLinkRule,
) {
    match updates.get_mut(&rule.rule_key) {
        Some(existing) => {
            existing.template = rule.template;
            existing.token_len = rule.token_len;
            existing.target = rule.target;
            existing.hits_delta = existing.hits_delta.saturating_add(rule.hits_delta);
        }
        None => {
            updates.insert(rule.rule_key.clone(), rule);
        }
    }
}

fn cut_why(mut s: String) -> String {
    cut_text(&mut s, MAX_WHY_CHARS);
    s
}

struct Task {
    parts: IntakeParts,
    newest: watch::Receiver<i64>,
    timing: Option<watch::Receiver<CollectorTiming>>,
    failing: Option<Duration>,
}

impl Task {
    async fn main(&mut self) {
        loop {
            match self.session().await {
                Ok(()) | Err(Stop::Ended) => return,
                Err(Stop::Failed(why)) => {
                    let wait = match self.failing {
                        None => RETRY,
                        Some(w) => (w * 2).min(MAX_RETRY),
                    };
                    self.failing = Some(wait);
                    tracing::warn!(error = %why, retry_in_secs = wait.as_secs(), "categorizer intake failed");
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }

    fn current_timing(&self) -> CollectorTiming {
        self.timing
            .as_ref()
            .map(|r| *r.borrow())
            .unwrap_or_default()
    }

    async fn flush_fast_links(
        &self,
        decisions: &mut Vec<CategorizedEvent>,
        rule_updates: &mut BTreeMap<String, UpsertFastLinkRule>,
        wake_ws: &mut BTreeSet<WorkstreamId>,
        through: Option<i64>,
    ) -> Result<(), Stop> {
        if decisions.is_empty() {
            return Ok(());
        }
        let at = self.parts.wall.now().into();
        let write = FastLinkWrite {
            at,
            through,
            decisions: std::mem::take(decisions),
            rules: std::mem::take(rule_updates).into_values().collect(),
        };
        self.parts.store.apply_fast_links(write).await?;
        let wake: Vec<WorkstreamId> = std::mem::take(wake_ws).into_iter().collect();
        if !wake.is_empty() {
            self.parts.store.notify_linked_workstreams(wake).await?;
        }
        Ok(())
    }

    async fn session(&mut self) -> Result<(), Stop> {
        let mut cursor = self.parts.store.begin_intake().await?;
        let mut collector = Collector::new(self.current_timing(), MAX_EVENTS);
        let mut read = Read {
            through: cursor,
            ..Default::default()
        };

        loop {
            if let Some(rx) = &self.timing {
                collector.set_timing(*rx.borrow());
            }

            // Read more events if the collector has room and is not capped on a noisy subject.
            if collector.has_capacity() && !read.capped_on_subject {
                let batch = self
                    .parts
                    .store
                    .events_after(read.through, MAX_EVENTS_AFTER)
                    .await?;
                if !batch.is_empty() {
                    let now_ts: Timestamp = self.parts.wall.now().into();
                    let active_rules = self.parts.store.active_fast_link_rules(now_ts).await?;
                    let (subject_rules, mut template_rules) = index_active_rules(active_rules);

                    let mut fast_decisions: Vec<CategorizedEvent> = Vec::new();
                    let mut fast_rule_updates: BTreeMap<String, UpsertFastLinkRule> =
                        BTreeMap::new();
                    let mut fast_wake_ws: BTreeSet<WorkstreamId> = BTreeSet::new();
                    let mut skipped_any = false;
                    let mut flushed_collector = false;
                    let before_through = read.through;

                    for (seq, se) in batch {
                        let ce = CategorizerEvent {
                            bridge: se.bridge.clone(),
                            event: se.event.clone(),
                            answered: se.answered,
                            history: se.history,
                            sent_by_armageddon: se.sent_by_armageddon,
                            occurrences: 1,
                            window_end: None,
                            sample_hosts: Vec::new(),
                        };
                        let key = ce.key();

                        // Mechanical skips settle immediately.
                        match rule(&ce) {
                            Ruled::Skip(Skip::ArmageddonSent) => {
                                skipped_any = true;
                                collector.remove(&ce);
                                read.remove_pending(&key);
                                self.parts
                                    .store
                                    .on_armageddon_sent(
                                        se.bridge.clone(),
                                        se.event.id.clone(),
                                        se.event.subject.clone(),
                                    )
                                    .await?;
                                read.through = seq;
                                continue;
                            }
                            Ruled::Skip(_) => {
                                skipped_any = true;
                                collector.remove(&ce);
                                read.remove_pending(&key);
                                read.through = seq;
                                continue;
                            }
                            Ruled::Ask => {}
                        }

                        // Layer 0 #1: Already linked events short-circuit the Categorizer.
                        let existing_ws = linked_workstreams(&se);
                        if !existing_ws.is_empty() {
                            collector.remove(&ce);
                            read.remove_pending(&key);
                            if !se.already_categorized {
                                fast_decisions.push(CategorizedEvent {
                                    key,
                                    action: CategorizeAction::Link,
                                    workstream_ids: existing_ws
                                        .iter()
                                        .map(|id| id.as_str().to_owned())
                                        .collect(),
                                    proposal_key: None,
                                    proposal_title: None,
                                    proposal_goal: None,
                                    proposal_priority: None,
                                    proposal_folders: Vec::new(),
                                    why: "Fast-linked (already linked)".to_owned(),
                                    fast_link_key: None,
                                });
                                for ws in existing_ws {
                                    fast_wake_ws.insert(ws);
                                }
                            } else {
                                skipped_any = true;
                            }
                            read.through = seq;
                            continue;
                        }

                        // Idempotent replay skip: already categorized after latest revision.
                        if se.already_categorized {
                            collector.remove(&ce);
                            read.remove_pending(&key);
                            skipped_any = true;
                            read.through = seq;
                            continue;
                        }

                        // Layers 2 & 1: persisted fast-link lookup, then Drain collapse / Collector.
                        if is_template_clustered(&se.event) {
                            let norm = normalize_event(&se.bridge, &se.event);

                            // Layer 2: persisted template fast-link cache lookup.
                            if let Some((cidx, _changed)) = template_rules.match_existing(&norm)
                                && let Some(cluster) = template_rules.get(cidx)
                            {
                                let matched_rule = &cluster.payload;
                                let updated_template = template_string(&cluster.tokens);
                                let updated_token_len =
                                    u32::try_from(cluster.tokens.len()).unwrap_or(u32::MAX);
                                if let Some((decision, target_input, wake)) =
                                    build_fast_link_decision(
                                        key.clone(),
                                        matched_rule,
                                        "Fast-linked (matching template)",
                                        true,
                                    )
                                {
                                    fast_decisions.push(decision);
                                    for ws in wake {
                                        fast_wake_ws.insert(ws);
                                    }
                                    coalesce_rule_update(
                                        &mut fast_rule_updates,
                                        UpsertFastLinkRule {
                                            rule_key: matched_rule.rule_key.clone(),
                                            rule_kind: matched_rule.rule_kind,
                                            bridge: matched_rule.bridge.clone(),
                                            event_kind: matched_rule.event_kind.clone(),
                                            subject: matched_rule.subject.clone(),
                                            meta_key: matched_rule.meta_key.clone(),
                                            token_len: updated_token_len,
                                            template: updated_template,
                                            target: target_input,
                                            hits_delta: 1,
                                        },
                                    );
                                    collector.remove(&ce);
                                    read.remove_pending(&key);
                                    read.through = seq;
                                    continue;
                                }
                            }

                            // Edit to an already-pending cluster representative: replace in place.
                            if let Some(&cidx) = read.rep_to_cluster.get(&key)
                                && let Some(cluster) = read.pending_templates.get(cidx)
                            {
                                let total = 1 + cluster.payload.siblings.len();
                                let mut updated = ce;
                                updated.occurrences = total;
                                updated.window_end =
                                    (total > 1).then(|| cluster.payload.window_end.to_string());
                                updated.sample_hosts = cluster.payload.sample_hosts.clone();
                                read.stored.insert(key, (seq, se));
                                collector.insert(updated, std::time::Instant::now());
                                read.through = seq;
                                continue;
                            }

                            // Layer 1: Drain in-batch collapsing onto an existing pending cluster.
                            if let Some((cidx, _changed)) =
                                read.pending_templates.match_existing(&norm)
                                && read.pending_templates.get(cidx).is_some_and(|c| {
                                    c.payload.siblings.len() < MAX_COLLAPSED_SIBLINGS_PER_CLUSTER
                                })
                                && let Some(cluster) = read.pending_templates.get_mut(cidx)
                            {
                                cluster.payload.siblings.push((seq, se.clone()));
                                if se.event.occurred_at > cluster.payload.window_end {
                                    cluster.payload.window_end = se.event.occurred_at;
                                }
                                if let Some(host) = extract_sample_host(&se.event)
                                    && cluster.payload.sample_hosts.len() < MAX_SAMPLE_HOSTS
                                    && !cluster.payload.sample_hosts.contains(&host)
                                {
                                    cluster.payload.sample_hosts.push(host);
                                }
                                let occurrences = 1 + cluster.payload.siblings.len();
                                let window_end = Some(cluster.payload.window_end.to_string());
                                let sample_hosts = cluster.payload.sample_hosts.clone();
                                let rep_key = cluster.payload.rep_key.clone();
                                collector.update_collapse(
                                    &rep_key,
                                    occurrences,
                                    window_end,
                                    sample_hosts,
                                );
                                read.through = seq;
                                continue;
                            }

                            // New uncached template: check capacity without advancing cursor.
                            if !collector.has_capacity() {
                                break;
                            }

                            // Per-subject distinct-template cap.
                            let subject_str = se.event.subject.as_str();
                            let distinct_for_subject = read
                                .pending_templates
                                .clusters()
                                .iter()
                                .filter(|c| {
                                    c.payload.bridge == se.bridge
                                        && c.payload.subject == subject_str
                                })
                                .count();
                            if distinct_for_subject >= MAX_DISTINCT_TEMPLATES_PER_SUBJECT {
                                let now = std::time::Instant::now();
                                if collector.cooldown_elapsed(now) && !collector.is_empty() {
                                    self.flush_fast_links(
                                        &mut fast_decisions,
                                        &mut fast_rule_updates,
                                        &mut fast_wake_ws,
                                        None,
                                    )
                                    .await?;
                                    let burst = collector.take_at(now);
                                    self.flush(burst, &mut read).await?;
                                    cursor = read.through;
                                    self.failing = None;
                                    flushed_collector = true;
                                    break;
                                }
                                read.capped_on_subject = true;
                                break;
                            }

                            // Insert new pending cluster and push representative to Collector.
                            let mut sample_hosts = Vec::new();
                            if let Some(host) = extract_sample_host(&se.event) {
                                sample_hosts.push(host);
                            }
                            let meta_key = norm.bucket.meta_key.clone();
                            let cidx = read.pending_templates.seed(
                                norm.bucket,
                                norm.tokens,
                                PendingCluster {
                                    rep_key: key.clone(),
                                    bridge: se.bridge.clone(),
                                    event_kind: se.event.kind.as_str().to_owned(),
                                    subject: se.event.subject.as_str().to_owned(),
                                    meta_key,
                                    siblings: Vec::new(),
                                    window_end: se.event.occurred_at,
                                    sample_hosts: sample_hosts.clone(),
                                },
                            );
                            read.rep_to_cluster.insert(key.clone(), cidx);

                            let mut rep = ce;
                            rep.occurrences = 1;
                            rep.window_end = None;
                            rep.sample_hosts = sample_hosts;

                            read.seqs.push(seq);
                            read.stored.insert(key, (seq, se));
                            read.through = seq;
                            let now = std::time::Instant::now();
                            if let Some(burst) = collector.push(rep, now) {
                                self.flush_fast_links(
                                    &mut fast_decisions,
                                    &mut fast_rule_updates,
                                    &mut fast_wake_ws,
                                    None,
                                )
                                .await?;
                                self.flush(burst, &mut read).await?;
                                cursor = read.through;
                                self.failing = None;
                                flushed_collector = true;
                                break;
                            }
                        } else {
                            // Layer 2: persisted 1:1 subject fast-link lookup (never Discard).
                            let rule_key = subject_rule_key(&se.bridge, &se.event.subject);
                            if let Some(matched_rule) = subject_rules.get(&rule_key)
                                && let Some((decision, target_input, wake)) =
                                    build_fast_link_decision(
                                        key.clone(),
                                        matched_rule,
                                        "Fast-linked (matching subject)",
                                        false,
                                    )
                            {
                                fast_decisions.push(decision);
                                for ws in wake {
                                    fast_wake_ws.insert(ws);
                                }
                                coalesce_rule_update(
                                    &mut fast_rule_updates,
                                    UpsertFastLinkRule {
                                        rule_key: matched_rule.rule_key.clone(),
                                        rule_kind: matched_rule.rule_kind,
                                        bridge: matched_rule.bridge.clone(),
                                        event_kind: matched_rule.event_kind.clone(),
                                        subject: matched_rule.subject.clone(),
                                        meta_key: matched_rule.meta_key.clone(),
                                        token_len: matched_rule.token_len,
                                        template: matched_rule.template.clone(),
                                        target: target_input,
                                        hits_delta: 1,
                                    },
                                );
                                collector.remove(&ce);
                                read.remove_pending(&key);
                                read.through = seq;
                                continue;
                            }

                            // Layer 1: uncached 1:1 entity goes to Collector.
                            if !collector.has_capacity() && !read.stored.contains_key(&key) {
                                break;
                            }
                            read.seqs.push(seq);
                            read.stored.insert(key, (seq, se));
                            read.through = seq;
                            let now = std::time::Instant::now();
                            if let Some(burst) = collector.push(ce, now) {
                                self.flush_fast_links(
                                    &mut fast_decisions,
                                    &mut fast_rule_updates,
                                    &mut fast_wake_ws,
                                    None,
                                )
                                .await?;
                                self.flush(burst, &mut read).await?;
                                cursor = read.through;
                                self.failing = None;
                                flushed_collector = true;
                                break;
                            }
                        }
                    }

                    // Persist any accumulated fast-links, or advance cursor for pure skips.
                    if !fast_decisions.is_empty() {
                        let advance =
                            (collector.is_empty() && read.through > cursor).then_some(read.through);
                        self.flush_fast_links(
                            &mut fast_decisions,
                            &mut fast_rule_updates,
                            &mut fast_wake_ws,
                            advance,
                        )
                        .await?;
                        if advance.is_some() {
                            cursor = read.through;
                            read.clear_pending();
                            self.failing = None;
                        }
                    } else if skipped_any && collector.is_empty() && read.through > cursor {
                        let at = self.parts.wall.now().into();
                        self.parts
                            .store
                            .record_categorize(CategorizeWrite {
                                at,
                                through: read.through,
                                events: Vec::new(),
                                decisions: Vec::new(),
                                fast_link_rules: Vec::new(),
                                cost_usd: None,
                                model: None,
                                version: None,
                            })
                            .await?;
                        cursor = read.through;
                        read.clear_pending();
                        self.failing = None;
                    }

                    if (read.through > before_through || flushed_collector)
                        && collector.has_capacity()
                        && !read.capped_on_subject
                    {
                        continue;
                    }
                }
            }

            // Wait for either the collector deadline, new stored events, or a timing update.
            let deadline = collector.next_deadline().map(Instant::from_std);
            let sleep = async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(dl).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let timing_changed = async {
                match &mut self.timing {
                    Some(rx) => rx.changed().await.ok(),
                    None => std::future::pending::<Option<()>>().await,
                }
            };
            tokio::select! {
                _ = sleep => {
                    let now = std::time::Instant::now();
                    if let Some(burst) = collector.due(now) {
                        self.flush(burst, &mut read).await?;
                        cursor = read.through;
                        self.failing = None;
                    }
                }
                res = self.newest.changed() => {
                    if res.is_err() {
                        return Err(Stop::Ended);
                    }
                }
                _ = timing_changed => {}
            }
        }
    }

    async fn flush(&self, burst: Vec<CategorizerEvent>, read: &mut Read) -> Result<(), Stop> {
        let active_workstreams = self.parts.store.active_workstreams().await?;
        let pending_proposals = self.parts.store.pending_proposals().await?;
        let categorizer_notes = self.parts.store.categorizer_notes().await?;

        let nonce = Nonce::fresh().map_err(|e| Stop::Failed(format!("no nonce: {e}")))?;
        let input = CategorizerInput {
            events: burst,
            active_workstreams,
            pending_proposals,
            categorizer_notes,
        };
        let result = categorize(
            self.parts.inference.as_ref(),
            &self.parts.categorizer,
            nonce,
            &input,
        )
        .await
        .map_err(|e| Stop::Failed(e.to_string()))?;

        let mut expanded_decisions: Vec<CategorizedEvent> = Vec::with_capacity(result.events.len());
        let mut all_seqs: Vec<i64> = Vec::with_capacity(result.events.len());
        let mut learned_rules: BTreeMap<String, UpsertFastLinkRule> = BTreeMap::new();
        let mut linked_ws: BTreeSet<String> = BTreeSet::new();

        for mut d in result.events {
            if d.action == CategorizeAction::Link {
                for ws in &d.workstream_ids {
                    linked_ws.insert(ws.clone());
                }
            }

            if let Some(&cidx) = read.rep_to_cluster.get(&d.key)
                && let Some(cluster) = read.pending_templates.get(cidx)
            {
                let total = 1 + cluster.payload.siblings.len();
                let tpl = template_string(&cluster.tokens);
                let rule_key = template_rule_key(
                    &cluster.bucket.bridge,
                    &cluster.bucket.kind,
                    &cluster.bucket.subject,
                    &cluster.bucket.meta_key,
                    &tpl,
                );
                let applied_key = if let Some(target) = rule_target_from_decision(&d, true) {
                    coalesce_rule_update(
                        &mut learned_rules,
                        UpsertFastLinkRule {
                            rule_key: rule_key.clone(),
                            rule_kind: FastLinkRuleKind::Template,
                            bridge: cluster.payload.bridge.clone(),
                            event_kind: cluster.payload.event_kind.clone(),
                            subject: cluster.payload.subject.clone(),
                            meta_key: cluster.payload.meta_key.clone(),
                            token_len: u32::try_from(cluster.tokens.len()).unwrap_or(u32::MAX),
                            template: tpl,
                            target,
                            hits_delta: u64::try_from(total).unwrap_or(u64::MAX),
                        },
                    );
                    Some(rule_key)
                } else {
                    None
                };

                d.fast_link_key = applied_key.clone();
                if let Some((rep_seq, _)) = read.stored.get(&d.key) {
                    all_seqs.push(*rep_seq);
                }
                if cluster.payload.siblings.is_empty() {
                    expanded_decisions.push(d);
                } else {
                    let sib_why =
                        cut_why(format!("Collapsed with {total} similar events: {}", d.why));
                    let template_decision = d.clone();
                    expanded_decisions.push(d);
                    for (sib_seq, sib_se) in &cluster.payload.siblings {
                        let mut sib = template_decision.clone();
                        sib.key = EventKey {
                            bridge: sib_se.bridge.clone(),
                            id: sib_se.event.id.clone(),
                        };
                        sib.fast_link_key = applied_key.clone();
                        sib.why = sib_why.clone();
                        expanded_decisions.push(sib);
                        all_seqs.push(*sib_seq);
                    }
                }
            } else if let Some((seq, se)) = read.stored.get(&d.key) {
                if let Some(target) = rule_target_from_decision(&d, false) {
                    let rule_key = subject_rule_key(&se.bridge, &se.event.subject);
                    coalesce_rule_update(
                        &mut learned_rules,
                        UpsertFastLinkRule {
                            rule_key: rule_key.clone(),
                            rule_kind: FastLinkRuleKind::Subject,
                            bridge: se.bridge.clone(),
                            event_kind: se.event.kind.as_str().to_owned(),
                            subject: se.event.subject.as_str().to_owned(),
                            meta_key: String::new(),
                            token_len: 0,
                            template: String::new(),
                            target,
                            hits_delta: 1,
                        },
                    );
                    d.fast_link_key = Some(rule_key);
                }
                all_seqs.push(*seq);
                expanded_decisions.push(d);
            } else {
                expanded_decisions.push(d);
            }
        }

        let at = self.parts.wall.now().into();
        self.parts
            .store
            .record_categorize(CategorizeWrite {
                at,
                through: read.through,
                events: all_seqs,
                decisions: expanded_decisions,
                fast_link_rules: learned_rules.into_values().collect(),
                cost_usd: result.cost_usd,
                model: result.model,
                version: result.version,
            })
            .await?;

        let wake_ids: Vec<WorkstreamId> = linked_ws
            .into_iter()
            .filter_map(|s| s.parse::<WorkstreamId>().ok())
            .collect();
        if !wake_ids.is_empty() {
            self.parts.store.notify_linked_workstreams(wake_ids).await?;
        }

        read.clear_pending();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use armageddon_proto::Event;
    use armageddon_proto::local_api::workstreams::Priority;
    use jiff::SignedDuration;
    use jiff::tz::TimeZone;
    use serde_json::{Value, json};

    use super::*;
    use crate::categorizer::ActiveWorkstream;
    use crate::fake::{Answer, FakeInference};
    use crate::governor::SystemWall;
    use crate::host::memory::MemoryStore;

    fn ws(n: u64) -> WorkstreamId {
        format!("ws_01JFW{n:021}")
            .parse()
            .expect("valid test workstream id")
    }

    fn bridge(name: &str) -> BridgeId {
        name.parse().expect("valid test bridge id")
    }

    fn active_ws(id: &WorkstreamId, title: &str) -> ActiveWorkstream {
        ActiveWorkstream {
            id: id.as_str().to_owned(),
            title: title.to_owned(),
            goal: None,
            priority: Priority::High,
            folders: Vec::new(),
            linked_refs: Vec::new(),
        }
    }

    fn stored_event(
        bridge_name: &str,
        id: &str,
        kind: &str,
        occurred_at: &str,
        subject: &str,
        text: &str,
        fields: Value,
    ) -> StoredEvent {
        let event: Event = serde_json::from_value(json!({
            "id": id,
            "kind": kind,
            "occurred_at": occurred_at,
            "subject": subject,
            "text": text,
            "fields": fields,
        }))
        .expect("valid test event");
        StoredEvent {
            bridge: bridge(bridge_name),
            event,
            revision: 1,
            workstream: None,
            workstreams: Vec::new(),
            answered: false,
            history: false,
            sent_by_armageddon: false,
            already_categorized: false,
        }
    }

    fn splunk_error_event(
        seq: i64,
        subject: &str,
        tenant: &str,
        host: &str,
        shard: i64,
        occurred_at: &str,
    ) -> StoredEvent {
        stored_event(
            "splunk",
            &format!("splunk:event:app~8~4E1F:8:{seq}@1797328500{seq:04}"),
            "query.result",
            occurred_at,
            subject,
            &format!(
                "2026-12-20T10:01:02Z ERROR tenant={tenant} timeout connecting to db shard {shard}"
            ),
            json!({
                "index": "prod",
                "sourcetype": "gw:log",
                "host": host,
            }),
        )
    }

    fn link_verdicts(count: usize, ws_id: &WorkstreamId, why: &str) -> Answer {
        let verdicts: Vec<Value> = (1..=count)
            .map(|i| {
                json!({
                    "event": format!("e{i}"),
                    "action": "link",
                    "workstream_ids": [ws_id.as_str()],
                    "proposal_key": null,
                    "proposal_title": null,
                    "proposal_goal": null,
                    "proposal_priority": null,
                    "proposal_folders": [],
                    "why": why,
                })
            })
            .collect();
        FakeInference::value(json!({ "verdicts": verdicts }))
    }

    fn discard_verdicts(count: usize, why: &str) -> Answer {
        let verdicts: Vec<Value> = (1..=count)
            .map(|i| {
                json!({
                    "event": format!("e{i}"),
                    "action": "discard",
                    "workstream_ids": [],
                    "proposal_key": null,
                    "proposal_title": null,
                    "proposal_goal": null,
                    "proposal_priority": null,
                    "proposal_folders": [],
                    "why": why,
                })
            })
            .collect();
        FakeInference::value(json!({ "verdicts": verdicts }))
    }

    fn extract_data_json(prompt: &str) -> Value {
        let mut lines = prompt.lines();
        while let Some(line) = lines.next() {
            if line.starts_with("<<<DATA ") && line.ends_with(">>>") {
                let json_line = lines.next().expect("data JSON line after <<<DATA>>>");
                return serde_json::from_str(json_line).expect("valid CategorizerData JSON");
            }
        }
        panic!("no <<<DATA ...>>> block found in prompt");
    }

    fn start_intake(
        store: &MemoryStore,
        inference: Arc<FakeInference>,
        timing: CollectorTiming,
    ) -> (Intake, watch::Sender<CollectorTiming>) {
        let (tx, rx) = watch::channel(timing);
        let intake = Intake::start_with_timing(
            IntakeParts {
                store: Arc::new(store.clone()),
                inference,
                categorizer: CategorizerConfig::new(PathBuf::from("/tmp/empty")),
                wall: Arc::new(SystemWall::new(TimeZone::UTC)),
            },
            Some(rx),
        );
        (intake, tx)
    }

    async fn wait_for_cursor(store: &MemoryStore, target: i64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while store.cursor() != Some(target) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for cursor {target}, currently {:?}",
                store.cursor()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn splunk_burst_collapses_1000_into_one_llm_call_then_fast_links_next_500() {
        let ws_1 = ws(1);
        let store = MemoryStore::new();
        store.set_cursor(0);
        store.set_active_workstreams(vec![active_ws(&ws_1, "DB shard timeouts")]);

        let base = jiff::Timestamp::from_second(1_797_760_800).expect("valid base timestamp");
        let batch1_tenants = [
            "acme_corp",
            "globex_inc",
            "initech_labs",
            "umbrella_org",
            "soylent_co",
        ];
        for i in 1..=1_000i64 {
            let tenant = batch1_tenants[(i as usize) % batch1_tenants.len()];
            let host = format!("prod-web-{:02}", (i % 8) + 1);
            let ts = (base + SignedDuration::from_secs(i)).to_string();
            store.push_event(
                i,
                splunk_error_event(
                    i,
                    "splunk:search:armageddon/db-errors",
                    tenant,
                    &host,
                    i,
                    &ts,
                ),
            );
        }

        // Only ONE scripted Categorizer answer: any second LLM call will fail.
        let fake = Arc::new(FakeInference::new(vec![link_verdicts(
            1,
            &ws_1,
            "DB shard timeout errors belong to ws_1.",
        )]));
        let timing = CollectorTiming {
            debounce: Duration::from_millis(10),
            cooldown: Duration::from_millis(10),
            fast_lane_cooldown: Some(Duration::from_millis(10)),
        };
        let (intake, _timing_tx) = start_intake(&store, Arc::clone(&fake), timing);

        wait_for_cursor(&store, 1_000).await;

        // Phase 1: exactly 1 Categorizer LLM call with occurrences=1000 and sample_hosts.
        let reqs = fake.requests();
        assert_eq!(
            reqs.len(),
            1,
            "1,000 matching Splunk events must use 1 LLM call"
        );
        let data = extract_data_json(&reqs[0].0.prompt);
        let events = data["events"].as_array().expect("events array");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["occurrences"], 1_000);
        let sample_hosts = events[0]["sample_hosts"]
            .as_array()
            .expect("sample_hosts array");
        assert_eq!(sample_hosts.len(), MAX_SAMPLE_HOSTS);
        let expected_window_end = (base + SignedDuration::from_secs(1_000)).to_string();
        assert_eq!(events[0]["window_end"], expected_window_end);

        let cat_writes = store.categorize_writes();
        assert_eq!(cat_writes.len(), 1);
        assert_eq!(cat_writes[0].through, 1_000);
        assert_eq!(cat_writes[0].events.len(), 1_000);
        assert_eq!(cat_writes[0].decisions.len(), 1_000);
        assert_eq!(cat_writes[0].fast_link_rules.len(), 1);

        let learned = &cat_writes[0].fast_link_rules[0];
        assert_eq!(learned.rule_kind, FastLinkRuleKind::Template);
        assert!(
            learned.template.contains("tenant=<*>"),
            "expected generalized tenant wildcard, got {:?}",
            learned.template
        );
        assert_eq!(learned.hits_delta, 1_000);
        assert_eq!(
            learned.target,
            FastLinkRuleTargetInput::Workstreams(vec![ws_1.clone()])
        );

        for (idx, decision) in cat_writes[0].decisions.iter().enumerate() {
            assert_eq!(decision.action, CategorizeAction::Link);
            assert_eq!(decision.workstream_ids, vec![ws_1.as_str()]);
            assert_eq!(
                decision.fast_link_key.as_deref(),
                Some(learned.rule_key.as_str())
            );
            assert!(decision.why.chars().count() <= MAX_WHY_CHARS);
            if idx > 0 {
                assert!(
                    decision
                        .why
                        .starts_with("Collapsed with 1000 similar events:"),
                    "unexpected sibling why: {:?}",
                    decision.why
                );
            }
        }
        let notified_after_batch1 = store.notified_workstreams().len();
        assert!(store.notified_workstreams().contains(&ws_1));

        // Phase 2: 500 more matching Splunk errors with brand-new tenant slugs -> 0 LLM calls.
        let batch2_tenants = [
            "stark_ind",
            "wayne_ent",
            "hooli_cloud",
            "pied_piper",
            "cyberdyne_sys",
        ];
        for i in 1_001..=1_500i64 {
            let tenant = batch2_tenants[(i as usize) % batch2_tenants.len()];
            let host = format!("prod-web-{:02}", (i % 8) + 1);
            let ts = (base + SignedDuration::from_secs(i)).to_string();
            store.push_event(
                i,
                splunk_error_event(
                    i,
                    "splunk:search:armageddon/db-errors",
                    tenant,
                    &host,
                    i,
                    &ts,
                ),
            );
        }
        intake.stored(1_500);
        wait_for_cursor(&store, 1_500).await;

        assert_eq!(
            fake.requests().len(),
            1,
            "second 500 matching events must make 0 additional LLM calls"
        );
        assert_eq!(store.categorize_writes().len(), 1);
        let fl_writes = store.fast_link_writes();
        let total_fl_decisions: usize = fl_writes.iter().map(|w| w.decisions.len()).sum();
        assert_eq!(total_fl_decisions, 500);
        for w in &fl_writes {
            for d in &w.decisions {
                assert_eq!(d.action, CategorizeAction::Link);
                assert_eq!(d.workstream_ids, vec![ws_1.as_str()]);
                assert_eq!(d.fast_link_key.as_deref(), Some(learned.rule_key.as_str()));
            }
        }
        let total_fl_hits: u64 = fl_writes
            .iter()
            .flat_map(|w| &w.rules)
            .map(|r| r.hits_delta)
            .sum();
        assert_eq!(total_fl_hits, 500);
        assert!(
            store.notified_workstreams().len() > notified_after_batch1,
            "ws_1 must be notified for fast-linked batch 2"
        );

        intake.close().await;
    }

    #[tokio::test]
    async fn subject_fast_link_caches_links_and_never_caches_discard() {
        let ws_1 = ws(1);
        let store = MemoryStore::new();
        store.set_cursor(0);
        store.set_active_workstreams(vec![active_ws(&ws_1, "Checkout incident")]);

        let fake = Arc::new(FakeInference::new(vec![
            // Call 1: Thread A msg #1 -> Link ws_1 (learns Subject rule).
            link_verdicts(1, &ws_1, "Checkout discussion."),
            // Call 2: Thread B msg #1 -> Discard (must NOT learn Subject discard rule).
            discard_verdicts(1, "Casual chatter."),
            // Call 3: Thread B msg #2 -> Link ws_1 (reaches Categorizer because Discard wasn't cached).
            link_verdicts(1, &ws_1, "Now actionable for checkout."),
        ]));
        let timing = CollectorTiming {
            debounce: Duration::from_millis(10),
            cooldown: Duration::from_millis(10),
            fast_lane_cooldown: Some(Duration::from_millis(10)),
        };
        let (intake, _timing_tx) = start_intake(&store, Arc::clone(&fake), timing);

        // Thread A msg #1 -> Categorizer call #1.
        store.push_event(
            1,
            stored_event(
                "slack",
                "slack:msg:C1:1734259000.000001",
                "message.channel",
                "2026-12-20T10:00:01Z",
                "slack:thread:C1:100",
                "Checkout latency spiked after deploy.",
                json!({}),
            ),
        );
        intake.stored(1);
        wait_for_cursor(&store, 1).await;
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(store.categorize_writes()[0].fast_link_rules.len(), 1);
        assert_eq!(
            store.categorize_writes()[0].fast_link_rules[0].rule_kind,
            FastLinkRuleKind::Subject
        );

        // Thread A reply #2 on same subject -> 0 additional LLM calls, fast-linked!
        store.push_event(
            2,
            stored_event(
                "slack",
                "slack:msg:C1:1734259000.000002",
                "message.channel",
                "2026-12-20T10:00:05Z",
                "slack:thread:C1:100",
                "Rolling back checkout worker now.",
                json!({}),
            ),
        );
        intake.stored(2);
        wait_for_cursor(&store, 2).await;
        assert_eq!(
            fake.requests().len(),
            1,
            "thread reply must fast-link with 0 LLM calls"
        );
        let fl_writes = store.fast_link_writes();
        assert_eq!(fl_writes.len(), 1);
        assert_eq!(fl_writes[0].decisions.len(), 1);
        assert_eq!(fl_writes[0].decisions[0].action, CategorizeAction::Link);
        assert_eq!(
            fl_writes[0].decisions[0].workstream_ids,
            vec![ws_1.as_str()]
        );
        assert_eq!(
            fl_writes[0].decisions[0].fast_link_key.as_deref(),
            Some("sub:slack:slack:thread:C1:100")
        );

        // Thread B msg #1 -> Discarded by Categorizer (call #2), NO subject rule created.
        store.push_event(
            3,
            stored_event(
                "slack",
                "slack:msg:C1:1734259000.000003",
                "message.channel",
                "2026-12-20T10:01:00Z",
                "slack:thread:C1:200",
                "Anyone up for coffee?",
                json!({}),
            ),
        );
        intake.stored(3);
        wait_for_cursor(&store, 3).await;
        assert_eq!(fake.requests().len(), 2);
        assert!(
            store.categorize_writes()[1].fast_link_rules.is_empty(),
            "discarded 1:1 subject must never persist a Subject discard rule"
        );
        assert_eq!(
            store.categorize_writes()[1].decisions[0].fast_link_key,
            None
        );

        // Thread B msg #2 on same subject -> still goes to Categorizer (call #3).
        store.push_event(
            4,
            stored_event(
                "slack",
                "slack:msg:C1:1734259000.000004",
                "message.channel",
                "2026-12-20T10:01:30Z",
                "slack:thread:C1:200",
                "Actually checkout just started throwing 500s.",
                json!({}),
            ),
        );
        intake.stored(4);
        wait_for_cursor(&store, 4).await;
        assert_eq!(
            fake.requests().len(),
            3,
            "second message in previously discarded thread must still reach Categorizer"
        );
        assert_eq!(store.categorize_writes().len(), 3);
        assert_eq!(
            store.categorize_writes()[2].decisions[0].action,
            CategorizeAction::Link
        );

        intake.close().await;
    }

    #[tokio::test]
    async fn already_linked_event_short_circuits_categorizer_and_notifies_workstream() {
        let ws_1 = ws(1);
        let store = MemoryStore::new();
        store.set_cursor(0);

        let mut linked_ev = stored_event(
            "jira",
            "jira:issue:PAY-42:1",
            "ticket.commented",
            "2026-12-20T10:00:00Z",
            "jira:issue:PAY-42",
            "Follow-up comment on an already linked issue.",
            json!({}),
        );
        linked_ev.workstreams = vec![ws_1.clone()];
        store.push_event(1, linked_ev);

        // Zero scripted answers: any Categorizer LLM call would fail.
        let fake = Arc::new(FakeInference::new(vec![]));
        let timing = CollectorTiming {
            debounce: Duration::from_millis(10),
            cooldown: Duration::from_millis(10),
            fast_lane_cooldown: Some(Duration::from_millis(10)),
        };
        let (intake, _timing_tx) = start_intake(&store, Arc::clone(&fake), timing);

        wait_for_cursor(&store, 1).await;

        assert!(
            fake.requests().is_empty(),
            "already-linked event must use 0 LLM calls"
        );
        assert!(store.categorize_writes().is_empty());
        let fl_writes = store.fast_link_writes();
        assert_eq!(fl_writes.len(), 1);
        assert_eq!(fl_writes[0].through, Some(1));
        assert_eq!(fl_writes[0].decisions.len(), 1);
        assert_eq!(fl_writes[0].decisions[0].action, CategorizeAction::Link);
        assert_eq!(
            fl_writes[0].decisions[0].workstream_ids,
            vec![ws_1.as_str()]
        );
        assert_eq!(
            fl_writes[0].decisions[0].why,
            "Fast-linked (already linked)"
        );
        assert_eq!(fl_writes[0].decisions[0].fast_link_key, None);
        assert_eq!(store.notified_workstreams(), vec![ws_1.clone()]);

        // Replaying an already-linked AND already-categorized event skips cleanly without duplicate writes.
        let mut replayed = stored_event(
            "jira",
            "jira:issue:PAY-42:2",
            "ticket.commented",
            "2026-12-20T10:01:00Z",
            "jira:issue:PAY-42",
            "Already categorized revision.",
            json!({}),
        );
        replayed.workstreams = vec![ws_1];
        replayed.already_categorized = true;
        store.push_event(2, replayed);
        intake.stored(2);
        wait_for_cursor(&store, 2).await;

        assert!(fake.requests().is_empty());
        assert_eq!(store.fast_link_writes().len(), 1);
        assert_eq!(store.notified_workstreams().len(), 1);

        intake.close().await;
    }

    const DISTINCT_SPLUNK_ERRORS: [&str; 15] = [
        "postgres connection pool exhausted waiting for primary writer",
        "redis cluster failover rejected stale sentinel epoch lock",
        "kafka consumer rebalance stalled on payments partition offset",
        "stripe webhook signature mismatch during invoice settlement callback",
        "vault lease renewal forbidden after kubernetes token expiry",
        "nginx upstream gateway closed keepalive socket mid response",
        "envoy circuit breaker tripped overflow pending grpc requests",
        "consul catalog healthcheck failed reporting degraded service mesh",
        "nomad scheduler placement blocked insufficient memory on nodes",
        "docker overlay filesystem inode limit reached pruning layers",
        "kubelet liveness probe timed out restarting worker container",
        "etcd raft leader election delayed excessive disk fsync",
        "minio bucket replication aborted checksum mismatch on object",
        "clickhouse merge tree part corrupted verifying column digest",
        "elasticsearch bulk indexing rejected write threadpool queue full",
    ];

    #[tokio::test]
    async fn per_subject_distinct_template_cap_splits_15_into_10_and_5_without_busy_spin() {
        let ws_1 = ws(1);
        let store = MemoryStore::new();
        store.set_cursor(0);
        store.set_active_workstreams(vec![active_ws(&ws_1, "Noisy search triage")]);

        for (idx, msg) in DISTINCT_SPLUNK_ERRORS.iter().enumerate() {
            let seq = (idx + 1) as i64;
            store.push_event(
                seq,
                stored_event(
                    "splunk",
                    &format!("splunk:event:noisy:{seq}"),
                    "query.result",
                    &format!("2026-12-20T10:00:{seq:02}Z"),
                    "splunk:search:armageddon/noisy",
                    msg,
                    json!({ "index": "prod", "host": "prod-web-01" }),
                ),
            );
        }

        let fake = Arc::new(FakeInference::new(vec![
            link_verdicts(10, &ws_1, "First 10 templates."),
            link_verdicts(5, &ws_1, "Remaining 5 templates."),
        ]));
        let timing = CollectorTiming {
            debounce: Duration::from_millis(10),
            cooldown: Duration::from_millis(20),
            fast_lane_cooldown: Some(Duration::from_millis(20)),
        };
        let (intake, _timing_tx) = start_intake(&store, Arc::clone(&fake), timing);

        wait_for_cursor(&store, 15).await;

        assert_eq!(fake.requests().len(), 2);
        let writes = store.categorize_writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].through, 10);
        assert_eq!(writes[0].decisions.len(), 10);
        assert_eq!(writes[1].through, 15);
        assert_eq!(writes[1].decisions.len(), 5);
        assert!(
            store.events_after_calls() <= 10,
            "intake should not busy-spin on per-subject cap; events_after_calls = {}",
            store.events_after_calls()
        );

        intake.close().await;
    }

    #[tokio::test]
    async fn per_subject_cap_during_cooldown_waits_without_busy_spinning() {
        let ws_1 = ws(1);
        let store = MemoryStore::new();
        store.set_cursor(0);
        store.set_active_workstreams(vec![active_ws(&ws_1, "Cooldown cap check")]);

        // Initial event sets `collector.last_run` so the subsequent 15 templates arrive mid-cooldown.
        store.push_event(
            1,
            stored_event(
                "slack",
                "slack:msg:C1:1734259000.000001",
                "message.channel",
                "2026-12-20T09:59:00Z",
                "slack:thread:C1:prime",
                "Priming event for cooldown.",
                json!({}),
            ),
        );

        let fake = Arc::new(FakeInference::new(vec![
            link_verdicts(1, &ws_1, "Priming event."),
            link_verdicts(10, &ws_1, "Capped batch of 10 during cooldown."),
            link_verdicts(5, &ws_1, "Drained remaining 5."),
        ]));
        let timing = CollectorTiming {
            debounce: Duration::from_millis(10),
            cooldown: Duration::from_millis(120),
            fast_lane_cooldown: Some(Duration::from_millis(120)),
        };
        let (intake, _timing_tx) = start_intake(&store, Arc::clone(&fake), timing);

        wait_for_cursor(&store, 1).await;

        for (idx, msg) in DISTINCT_SPLUNK_ERRORS.iter().enumerate() {
            let seq = (idx + 2) as i64;
            store.push_event(
                seq,
                stored_event(
                    "splunk",
                    &format!("splunk:event:cooldown:{seq}"),
                    "query.result",
                    &format!("2026-12-20T10:00:{seq:02}Z"),
                    "splunk:search:armageddon/cooldown-noisy",
                    msg,
                    json!({ "index": "prod", "host": "prod-web-02" }),
                ),
            );
        }
        intake.stored(16);
        // Nudge `newest` while capped during cooldown to verify we still do not re-read until flush.
        tokio::time::sleep(Duration::from_millis(15)).await;
        intake.stored(17);

        wait_for_cursor(&store, 16).await;

        assert_eq!(fake.requests().len(), 3);
        let writes = store.categorize_writes();
        assert_eq!(writes.len(), 3);
        assert_eq!(writes[1].through, 11);
        assert_eq!(writes[1].decisions.len(), 10);
        assert_eq!(writes[2].through, 16);
        assert_eq!(writes[2].decisions.len(), 5);
        assert!(
            store.events_after_calls() <= 12,
            "capped_on_subject must prevent busy-spinning during cooldown; events_after_calls = {}",
            store.events_after_calls()
        );

        intake.close().await;
    }
}
