//! Stage-1 triage (Proposal §2, §3, §5, §6): three mechanical skip rules first, then one
//! batched model call per burst with enabled plain-English playbooks and open-work context.
//!
//! [`triage_with_playbooks`] takes a burst (the daemon forms it; [`collector`] is how), skips
//! only `History`, `Tombstone`, and `ArmageddonSent`, and asks the model about the rest in calls
//! of at most `max_events` events and `max_bytes` of data each, one after another. Every event
//! comes back with a verdict or a reason to skip it: a call that fails, or leaves an event out,
//! gives that event a fallback verdict with `needs_you: true`.
//!
//! The [`TriageRecord`] keeps what each call was sent and what came back, as it came, so a
//! call can be replayed ([`replay`]) or re-evaluated from stored events ([`replay_events`]).

pub mod collector;
pub mod prompt;
pub mod rules;
pub mod schema;
pub mod view;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::ids::{PlaybookId, WorkstreamId};
use armageddon_proto::{BridgeId, Event, EventId, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::governor::day::micros;
use crate::model::Role;
use crate::prompt::{Nonce, data_json, mask_tokens, without_escaped};
use crate::runtime::{Inference, InferenceError, schema_for};
use crate::spec::{Budget, InferenceRequest};

pub use collector::{Collector, CollectorTiming};
pub use rules::{Ruled, rule};
use schema::{ModelWorkstreamAction, TriageAnswer, WHY_MAX};
pub use view::{OpenProposal, OpenRun, OpenWork, OpenWorkstream, TriagePlaybook};
use view::{TriageData, mask_playbook, view};

/// SPEC §6: an event id is unique within one bridge. Standalone
/// triage fixtures and earlier replay records have no bridge.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EventKey {
    Stored { bridge: BridgeId, id: EventId },
    Standalone(EventId),
}

impl EventKey {
    pub fn id(&self) -> &EventId {
        match self {
            Self::Stored { id, .. } | Self::Standalone(id) => id,
        }
    }
}

/// An event to triage, with what the daemon knows of it.
#[derive(Debug, Clone, PartialEq)]
pub struct TriageEvent {
    pub bridge: Option<BridgeId>,
    pub event: Event,
    /// The title of the workstream it was matched to.
    pub workstream: Option<String>,
    /// You replied in its subject after it (SPEC §10.1).
    pub answered: bool,
    /// It occurred before its scope was first declared, or, with no scope, before its
    /// bridge was added: history, never triaged ([`rules`]).
    pub history: bool,
    /// Echo of an action Armageddon itself sent: skipped to prevent feedback loops.
    pub sent_by_armageddon: bool,
    /// Related open workstreams, in-flight runs, and pending proposals (§6).
    pub open_work: OpenWork,
}

impl TriageEvent {
    pub fn key(&self) -> EventKey {
        let id = self.event.id.clone();
        match &self.bridge {
            Some(bridge) => EventKey::Stored {
                bridge: bridge.clone(),
                id,
            },
            None => EventKey::Standalone(id),
        }
    }

    pub fn new(event: Event) -> Self {
        Self {
            event,
            bridge: None,
            workstream: None,
            answered: false,
            history: false,
            sent_by_armageddon: false,
            open_work: OpenWork::default(),
        }
    }
}

/// Cheap Stage-1 workstream operation selected by triage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkstreamOp {
    #[default]
    None,
    Link {
        workstream: WorkstreamId,
    },
    Create {
        title: String,
        #[serde(default)]
        doing: bool,
    },
    Hide,
}

fn de_opt_playbook_id<'de, D>(deserializer: D) -> Result<Option<PlaybookId>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<String> = Option::deserialize(deserializer)?;
    Ok(raw.and_then(|s| PlaybookId::try_from(s).ok()))
}

/// What triage made of an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    /// Selected enabled playbook id, validated against the enabled playbooks list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_playbook_id"
    )]
    pub playbook: Option<PlaybookId>,
    /// Resolved human-readable name of `playbook`, when selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook_name: Option<String>,
    /// Stage-1 workstream action (none, link, create, or hide).
    #[serde(default)]
    pub workstream_op: WorkstreamOp,
    pub needs_you: bool,
    pub why: Why,
}

impl Verdict {
    fn fallback(fallback: Fallback) -> Self {
        Self {
            playbook: None,
            playbook_name: None,
            workstream_op: WorkstreamOp::None,
            needs_you: true,
            why: Why::Fallback { fallback },
        }
    }

    /// The part a replay compares.
    pub fn settled(&self) -> Settled {
        Settled {
            playbook: self.playbook.clone(),
            workstream_op: self.workstream_op.clone(),
            needs_you: self.needs_you,
        }
    }
}

/// Where a verdict came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Why {
    /// Legacy: kept for deserializing older 30-day `triage_records`.
    Rule { rule: Rule },
    Model {
        /// Cleaned: nothing invisible or reordering, at most [`WHY_MAX`] characters.
        #[serde(alias = "why_now")]
        why: String,
        /// Legacy: kept for deserializing older records.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raised: Option<Floor>,
    },
    Fallback {
        #[serde(flatten)]
        fallback: Fallback,
    },
}

/// Legacy: the rule that settled an event in older records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Answered,
    ReviewRequested,
    Alert,
    AlertResolved,
}

/// Legacy: floor metadata kept for deserializing older records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Floor {
    DirectMessage,
    Mention,
    Assigned,
}

/// Why an event isn't triage's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// A later revision will be read with its own sequence.
    Superseded,
    /// Deleted at the source (SPEC §10.3).
    Tombstone,
    /// Legacy: kept for deserializing older 30-day `triage_records`.
    Mine,
    /// Echo of an action Armageddon itself sent.
    ArmageddonSent,
    /// It occurred before its scope was first declared: a bridge's backfill.
    History,
}

/// Why an event has no verdict of the model's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "fallback", rename_all = "snake_case")]
pub enum Fallback {
    /// The call failed, or its answer didn't read. What it said is in the record alone:
    /// it may quote the model, or what an event steered the model to say.
    CallFailed { failure: Failure },
    /// The answer had no verdict for it.
    Missing,
    /// The answer had more than one.
    Duplicated,
    /// Its data alone is over a call's size.
    TooLarge,
}

/// What failed, in our words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// No prompt: no random nonce, or data that holds it.
    Prompt,
    /// A request the runtime refused before running it.
    Request,
    /// The runtime couldn't start.
    Spawn,
    /// It exited with no result.
    Exit,
    /// Its result says it failed, such as a spent budget.
    Failed,
    /// A result with no output.
    NoOutput,
    /// Output that doesn't read as the answer.
    Output,
    Timeout,
    /// The governor won't let it start: the role is off, or a daily cap is set and the call
    /// has no budget or one more than a day's.
    Refused,
}

impl Failure {
    pub fn of(e: &InferenceError) -> Self {
        match e {
            InferenceError::Spec(_) => Self::Request,
            InferenceError::Spawn(_) => Self::Spawn,
            InferenceError::Exit { .. } => Self::Exit,
            InferenceError::Failed { .. } => Self::Failed,
            InferenceError::NoOutput { .. } => Self::NoOutput,
            InferenceError::Mismatch { .. } => Self::Output,
            InferenceError::Timeout(_) => Self::Timeout,
            InferenceError::Refused(_) => Self::Refused,
        }
    }
}

/// Playbook, workstream operation, and needs_you — the part replay compares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub playbook: Option<PlaybookId>,
    pub workstream_op: WorkstreamOp,
    pub needs_you: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TriageConfig {
    /// An empty folder of the daemon's for the calls.
    pub cwd: PathBuf,
    /// The role's default when `None`.
    pub model: Option<String>,
    /// Each call's most (`--max-budget-usd`), when one is set; none by default.
    pub budget: Option<Budget>,
    /// Each call's.
    pub timeout: Duration,
    /// The most events in one call.
    pub max_events: usize,
    /// The most bytes of data in one call.
    pub max_bytes: usize,
}

/// The most events in one call.
pub const MAX_EVENTS: usize = 25;
/// The most bytes of data in one call.
pub const MAX_BYTES: usize = 96 * 1024;

impl TriageConfig {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            model: None,
            budget: None,
            timeout: Duration::from_secs(120),
            max_events: MAX_EVENTS,
            max_bytes: MAX_BYTES,
        }
    }
}

/// What [`triage_with_playbooks`] made of a burst.
#[derive(Debug, Clone, PartialEq)]
pub struct Triaged {
    /// In the burst's order.
    pub verdicts: Vec<(EventKey, Verdict)>,
    pub skipped: Vec<(EventKey, Skip)>,
    pub record: TriageRecord,
}

/// What [`replay_events`] produced for Phase 5 Replay.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayEventsOutcome {
    pub triaged: Triaged,
    pub cost_micros: u64,
}

/// A burst's triage, kept for replay: ids and outcomes, never the events themselves. What
/// the model saw of them is each call's prompt, kept as sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageRecord {
    pub at: Timestamp,
    /// What the rules made of each event of the burst, in its order.
    pub events: Vec<RecordEvent>,
    /// Events too large for a call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub too_large: Vec<EventKey>,
    pub calls: Vec<CallRecord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordEvent {
    pub id: EventKey,
    pub ruled: Ruled,
}

/// One call, as sent and as answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallRecord {
    /// The data block's refs, and the events they stand for.
    pub refs: Vec<CallRef>,
    /// The enabled playbooks sent in this call, for replay validation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub playbooks: Vec<TriagePlaybook>,
    /// The model asked for (`haiku`); the role's default when `None`.
    pub model_asked: Option<String>,
    pub system_prompt: String,
    pub prompt: String,
    pub schema: Value,
    /// The structured output, as it came.
    pub output: Option<Value>,
    /// What failed, in our words: no output, or output that didn't read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    /// What failed, in the runtime's or the parser's words, whole.
    pub error: Option<String>,
    /// What was done to the answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    /// The model that answered (`claude-haiku-5-5`).
    pub model: Option<String>,
    /// The runtime's version, read for this call.
    pub version: Option<String>,
    pub cost_usd: Option<f64>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallRef {
    #[serde(rename = "ref")]
    pub r#ref: String,
    pub event: EventKey,
}

/// What was done to a model's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "note", rename_all = "snake_case")]
pub enum Note {
    /// A hidden (`hide`) verdict came with a playbook, which was dropped.
    NoisePlaybookDropped { event: String, playbook: String },
    /// A hidden (`hide`) verdict said it needs you; hidden, it can't.
    NoiseNeedsYouDropped { event: String },
    /// A verdict named a playbook id not in the enabled playbooks list; normalized to `None`.
    UnknownPlaybook { event: String, playbook: String },
    /// A verdict for a ref the call didn't have, ignored. The ref is cleaned and cut.
    UnknownRef { event: String },
}

/// Triage's answer for the burst `events`, at `at`, with no enabled playbooks.
pub async fn triage(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    events: Vec<TriageEvent>,
    at: Timestamp,
) -> Triaged {
    triage_with_playbooks(inference, cfg, events, &[], at).await
}

/// Stage-1 triage over `events` against the enabled `playbooks`, at `at`.
pub async fn triage_with_playbooks(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    events: Vec<TriageEvent>,
    playbooks: &[TriagePlaybook],
    at: Timestamp,
) -> Triaged {
    triage_with_playbooks_and_settings(inference, cfg, events, playbooks, at, || None).await
}

/// Re-evaluates stored `events` against `playbooks` for `triage.replay`, returning the
/// triaged outcomes and total cost in micro-dollars.
pub async fn replay_events(
    events: Vec<TriageEvent>,
    playbooks: &[TriagePlaybook],
    inference: &dyn Inference,
    cfg: &TriageConfig,
) -> ReplayEventsOutcome {
    let at = Timestamp::from(jiff::Timestamp::now());
    let triaged = triage_with_playbooks(inference, cfg, events, playbooks, at).await;
    let cost_micros = triaged
        .record
        .calls
        .iter()
        .filter_map(|c| c.cost_usd.and_then(micros))
        .fold(0u64, u64::saturating_add);
    ReplayEventsOutcome {
        triaged,
        cost_micros,
    }
}

/// A burst may be split into several model calls. Refresh settings between calls,
/// keeping the requested model in the record used for replay.
pub async fn triage_with_settings(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    events: Vec<TriageEvent>,
    at: Timestamp,
    snapshot: impl Fn() -> Option<(String, Option<f64>)>,
) -> Triaged {
    triage_with_playbooks_and_settings(inference, cfg, events, &[], at, snapshot).await
}

pub(crate) async fn triage_with_playbooks_and_settings(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    events: Vec<TriageEvent>,
    playbooks: &[TriagePlaybook],
    at: Timestamp,
    snapshot: impl Fn() -> Option<(String, Option<f64>)>,
) -> Triaged {
    let events = dedup(events);
    let masked_playbooks: Vec<TriagePlaybook> = playbooks.iter().map(mask_playbook).collect();
    let mut verdicts: HashMap<EventKey, Verdict> = HashMap::new();
    let mut skipped = Vec::new();
    let mut record = TriageRecord {
        at,
        events: Vec::new(),
        too_large: Vec::new(),
        calls: Vec::new(),
    };
    let mut asked = Vec::new();
    for te in &events {
        let ruled = rule(te);
        match &ruled {
            Ruled::Skip(s) => skipped.push((te.key(), *s)),
            Ruled::Decided(v) => {
                verdicts.insert(te.key(), v.clone());
            }
            Ruled::Ask(_) => asked.push(te),
        }
        record.events.push(RecordEvent {
            id: te.key(),
            ruled,
        });
    }
    let (parts, too_large) = split(&asked, &masked_playbooks, cfg);
    for id in too_large {
        verdicts.insert(id.clone(), Verdict::fallback(Fallback::TooLarge));
        record.too_large.push(id);
    }
    for part in parts {
        let (call, got) = call(inference, cfg, &part, &masked_playbooks, snapshot()).await;
        verdicts.extend(got);
        record.calls.push(call);
    }
    let verdicts = events
        .iter()
        .filter_map(|te| {
            let id = te.key();
            verdicts.remove(&id).map(|v| (id, v))
        })
        .collect();
    Triaged {
        verdicts,
        skipped,
        record,
    }
}

/// One of each id, the last in the place of the first, as the collector does.
fn dedup(events: Vec<TriageEvent>) -> Vec<TriageEvent> {
    let mut out: Vec<TriageEvent> = Vec::with_capacity(events.len());
    for te in events {
        match out
            .iter_mut()
            .find(|o| o.bridge == te.bridge && o.event.id == te.event.id)
        {
            Some(o) => *o = te,
            None => out.push(te),
        }
    }
    out
}

/// A call's events, with their refs.
struct Part {
    items: Vec<view::TriageItem>,
    refs: Vec<CallRef>,
}

/// `{"events":[` and `]}`.
const WRAPPER_BYTES: usize = 13;

fn item_bytes(item: &view::TriageItem) -> usize {
    data_json(item).map_or(usize::MAX, |s| s.len())
}

fn wrapper_bytes(playbooks: &[TriagePlaybook]) -> usize {
    if playbooks.is_empty() {
        return WRAPPER_BYTES;
    }
    let empty = TriageData {
        playbooks: playbooks.to_vec(),
        events: Vec::new(),
    };
    data_json(&empty).map_or(WRAPPER_BYTES, |s| s.len())
}

/// The asked events in calls of at most `max_events` and `max_bytes` of data, in the
/// burst's order; and those too large for any call.
fn split(
    asked: &[&TriageEvent],
    playbooks: &[TriagePlaybook],
    cfg: &TriageConfig,
) -> (Vec<Part>, Vec<EventKey>) {
    let max_events = cfg.max_events.max(1);
    let base_bytes = wrapper_bytes(playbooks);
    let mut parts: Vec<Part> = Vec::new();
    let mut too_large = Vec::new();
    let mut cur: Option<(Part, usize)> = None;
    for &te in asked {
        let mut placed = false;
        if let Some((part, bytes)) = cur.as_mut() {
            let r = format!("e{}", part.items.len() + 1);
            let item = view(te, &r);
            let n = item_bytes(&item);
            if part.items.len() < max_events
                && bytes.saturating_add(1).saturating_add(n) <= cfg.max_bytes
            {
                *bytes += 1 + n;
                push(part, item, te);
                placed = true;
            }
        }
        if placed {
            continue;
        }
        let item = view(te, "e1");
        let n = item_bytes(&item);
        if base_bytes.saturating_add(n) > cfg.max_bytes {
            too_large.push(te.key());
            continue;
        }
        if let Some((done, _)) = cur.take() {
            parts.push(done);
        }
        let mut part = Part {
            items: Vec::new(),
            refs: Vec::new(),
        };
        push(&mut part, item, te);
        cur = Some((part, base_bytes + n));
    }
    if let Some((done, _)) = cur {
        parts.push(done);
    }
    (parts, too_large)
}

fn push(part: &mut Part, item: view::TriageItem, te: &TriageEvent) {
    part.refs.push(CallRef {
        r#ref: item.r#ref.clone(),
        event: te.key(),
    });
    part.items.push(item);
}

async fn call(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    part: &Part,
    playbooks: &[TriagePlaybook],
    snapshot: Option<(String, Option<f64>)>,
) -> (CallRecord, Vec<(EventKey, Verdict)>) {
    let schema = schema_for::<TriageAnswer>();
    let (model, budget) = match snapshot {
        Some((model, usd)) => (Some(model), usd.map(Budget::usd).transpose()),
        None => (cfg.model.clone(), Ok(cfg.budget)),
    };
    let mut rec = CallRecord {
        refs: part.refs.clone(),
        playbooks: playbooks.to_vec(),
        model_asked: model.clone(),
        system_prompt: String::new(),
        prompt: String::new(),
        schema: schema.clone(),
        output: None,
        failure: None,
        error: None,
        notes: Vec::new(),
        model: None,
        version: None,
        cost_usd: None,
        duration_ms: 0,
    };
    let data = TriageData {
        playbooks: playbooks.to_vec(),
        events: part.items.clone(),
    };
    let built = match Nonce::fresh().and_then(|n| prompt::build_prompt(n, &data)) {
        Ok(b) => b,
        Err(e) => {
            rec.error = Some(e.to_string());
            rec.failure = Some(Failure::Prompt);
            let (got, _) = settle(Err(Failure::Prompt), &part.refs, playbooks);
            return (rec, got);
        }
    };
    rec.system_prompt = built.system().to_owned();
    rec.prompt = built.user().to_owned();
    let req = InferenceRequest {
        role: Role::Triage,
        cwd: cfg.cwd.clone(),
        model,
        system_prompt: rec.system_prompt.clone(),
        prompt: rec.prompt.clone(),
        budget: match budget {
            Ok(b) => b,
            Err(e) => {
                rec.error = Some(e.to_string());
                rec.failure = Some(Failure::Request);
                let (got, _) = settle(Err(Failure::Request), &part.refs, playbooks);
                return (rec, got);
            }
        },
        timeout: cfg.timeout,
    };
    let started = Instant::now();
    let answer = inference.generate_json(req, schema).await;
    rec.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let read = match answer {
        Ok(g) => {
            rec.model = g.model;
            rec.version = g.version;
            rec.cost_usd = g.cost_usd;
            let read = read_answer(&g.value);
            rec.output = Some(g.value);
            read.map_err(|why| {
                rec.error = Some(why);
                Failure::Output
            })
        }
        Err(e) => {
            rec.error = Some(mask_tokens(&e.to_string()).into_owned());
            Err(Failure::of(&e))
        }
    };
    rec.failure = read.as_ref().err().copied();
    let (got, notes) = settle(read, &part.refs, playbooks);
    rec.notes = notes;
    (rec, got)
}

/// The output as the answer type, or where it didn't match.
fn read_answer(output: &Value) -> Result<TriageAnswer, String> {
    serde_path_to_error::deserialize(output)
        .map_err(|e| format!("the output doesn't match at {}: {}", e.path(), e.inner()))
}

/// The verdicts a call's answer gives its refs.
fn settle(
    answer: Result<TriageAnswer, Failure>,
    refs: &[CallRef],
    playbooks: &[TriagePlaybook],
) -> (Vec<(EventKey, Verdict)>, Vec<Note>) {
    let answer = match answer {
        Ok(a) => a,
        Err(failure) => {
            let all = refs
                .iter()
                .map(|r| {
                    let v = Verdict::fallback(Fallback::CallFailed { failure });
                    (r.event.clone(), v)
                })
                .collect();
            return (all, Vec::new());
        }
    };
    let mut notes = Vec::new();
    let mut by_ref: HashMap<&str, Vec<&schema::ModelVerdict>> = HashMap::new();
    for v in &answer.verdicts {
        if refs.iter().any(|r| r.r#ref == v.event) {
            by_ref.entry(v.event.as_str()).or_default().push(v);
        } else {
            notes.push(Note::UnknownRef {
                event: clean(&v.event, 16),
            });
        }
    }
    let mut got = Vec::with_capacity(refs.len());
    for r in refs {
        let v = match by_ref.get(r.r#ref.as_str()).map(Vec::as_slice) {
            None | Some([]) => Verdict::fallback(Fallback::Missing),
            Some([one]) => from_model(one, playbooks, &mut notes),
            Some(_) => Verdict::fallback(Fallback::Duplicated),
        };
        got.push((r.event.clone(), v));
    }
    (got, notes)
}

fn resolve_playbook(
    raw: Option<&str>,
    event: &str,
    playbooks: &[TriagePlaybook],
    notes: &mut Vec<Note>,
) -> (Option<PlaybookId>, Option<String>) {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("null") {
        return (None, None);
    }
    if let Ok(id) = raw.parse::<PlaybookId>()
        && let Some(pb) = playbooks.iter().find(|p| p.id == id)
    {
        return (Some(pb.id.clone()), Some(pb.name.clone()));
    }
    notes.push(Note::UnknownPlaybook {
        event: event.to_owned(),
        playbook: clean(raw, 64),
    });
    (None, None)
}

fn from_model(
    v: &schema::ModelVerdict,
    playbooks: &[TriagePlaybook],
    notes: &mut Vec<Note>,
) -> Verdict {
    let mut needs_you = v.needs_you;
    let workstream_op = match v.workstream_action {
        ModelWorkstreamAction::None => WorkstreamOp::None,
        ModelWorkstreamAction::Hide => WorkstreamOp::Hide,
        ModelWorkstreamAction::Link => v
            .workstream_id
            .as_deref()
            .map(str::trim)
            .and_then(|s| s.parse::<WorkstreamId>().ok())
            .map_or(WorkstreamOp::None, |workstream| WorkstreamOp::Link {
                workstream,
            }),
        ModelWorkstreamAction::Create => {
            let title = v
                .workstream_title
                .as_deref()
                .map(|t| clean(t, MAX_LABEL_CHARS))
                .unwrap_or_default();
            if title.is_empty() {
                WorkstreamOp::None
            } else {
                let doing = v
                    .workstream_state
                    .as_deref()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("doing"));
                WorkstreamOp::Create { title, doing }
            }
        }
    };

    let (mut playbook, mut playbook_name) =
        resolve_playbook(v.playbook.as_deref(), &v.event, playbooks, notes);

    if workstream_op == WorkstreamOp::Hide {
        if let Some(p) = playbook.take() {
            playbook_name = None;
            notes.push(Note::NoisePlaybookDropped {
                event: v.event.clone(),
                playbook: p.as_str().to_owned(),
            });
        }
        if needs_you {
            needs_you = false;
            notes.push(Note::NoiseNeedsYouDropped {
                event: v.event.clone(),
            });
        }
    }

    Verdict {
        playbook,
        playbook_name,
        workstream_op,
        needs_you,
        why: Why::Model {
            why: clean(&v.why, WHY_MAX),
            raised: None,
        },
    }
}

/// Model text for showing: bridge tokens masked, nothing invisible or reordering, trimmed,
/// at most `max` characters.
pub fn clean(text: &str, max: usize) -> String {
    let masked = mask_tokens(text);
    without_escaped(&masked).trim().chars().take(max).collect()
}

/// A replay's findings.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReplayReport {
    pub differences: Vec<Difference>,
    /// The calls that failed now, by their place in the record.
    pub errors: Vec<(usize, String)>,
    pub cost_usd: f64,
}

/// An event whose playbook, workstream operation, or needs_you came out otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    pub event: EventKey,
    pub recorded: Settled,
    pub replayed: Settled,
}

/// Sends each call of `record` again, as it was sent, and compares the verdicts. `why`
/// is never a difference. `cfg` gives the folder, budget and timeout; each call asks for
/// the model it asked for then.
pub async fn replay(
    record: &TriageRecord,
    inference: &dyn Inference,
    cfg: &TriageConfig,
) -> ReplayReport {
    let mut report = ReplayReport::default();
    for (i, c) in record.calls.iter().enumerate() {
        let was = match &c.output {
            Some(v) => read_answer(v).map_err(|_| Failure::Output),
            None => Err(c.failure.unwrap_or(Failure::NoOutput)),
        };
        let recorded = settle(was, &c.refs, &c.playbooks).0;
        let req = InferenceRequest {
            role: Role::Triage,
            cwd: cfg.cwd.clone(),
            model: c.model_asked.clone(),
            system_prompt: c.system_prompt.clone(),
            prompt: c.prompt.clone(),
            budget: cfg.budget,
            timeout: cfg.timeout,
        };
        let now = match inference.generate_json(req, c.schema.clone()).await {
            Ok(g) => {
                report.cost_usd += g.cost_usd.unwrap_or(0.0);
                let is = read_answer(&g.value).map_err(|_| Failure::Output);
                settle(is, &c.refs, &c.playbooks).0
            }
            Err(e) => {
                report.errors.push((i, e.to_string()));
                continue;
            }
        };
        for ((id, was), (_, is)) in recorded.iter().zip(&now) {
            if was.settled() != is.settled() {
                report.differences.push(Difference {
                    event: id.clone(),
                    recorded: was.settled(),
                    replayed: is.settled(),
                });
            }
        }
    }
    report
}
