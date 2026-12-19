//! Triage (plan §3.4): rules first, then one batched call per burst of events.
//!
//! [`triage`] takes a burst (the daemon forms it; [`collector`] is how), settles what the
//! rules can, and asks the model about the rest in calls of at most `max_events` events and
//! `max_bytes` of data each, one after another. Every event comes back with a verdict or a
//! reason to skip it: a call that fails, or leaves an event out, gives that event
//! [`Kind::Unclassified`], which is shown as needing you.
//!
//! What the model says can only sort and label. On its word alone a hidden event starts
//! nothing: a noise verdict loses its playbook before any floor raises the event.
//!
//! The [`TriageRecord`] keeps what each call was sent and what came back, as it came, so a
//! call can be replayed ([`replay`]) against another model or version.

pub mod collector;
pub mod prompt;
pub mod rules;
pub mod schema;
pub mod view;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use armageddon_proto::{BridgeId, Event, EventId, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::Role;
use crate::prompt::{Nonce, data_json, mask_tokens, without_escaped};
use crate::runtime::{Inference, InferenceError, schema_for};
use crate::spec::{Budget, InferenceRequest};

pub use collector::{Collector, CollectorTiming};
pub use rules::{Ruled, rule};
use schema::{ModelKind, TriageAnswer, WHY_NOW_MAX};
use view::{TriageData, view};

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
    /// bridge was added: history, never triaged ([`rules`], rule 0).
    pub history: bool,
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
        }
    }
}

/// What an event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Ask,
    Review,
    Incident,
    Update,
    /// Hidden.
    Noise,
    /// Triage couldn't say; shown as needing you.
    Unclassified,
}

/// What may run for it, once the person allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Playbook {
    Reply,
    Review,
    Investigate,
    Fix,
}

impl Playbook {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Review => "review",
            Self::Investigate => "investigate",
            Self::Fix => "fix",
        }
    }
}

/// What triage made of an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub kind: Kind,
    pub needs_you: bool,
    pub playbook: Option<Playbook>,
    pub why: Why,
}

impl Verdict {
    fn fallback(fallback: Fallback) -> Self {
        Self {
            kind: Kind::Unclassified,
            needs_you: true,
            playbook: None,
            why: Why::Fallback { fallback },
        }
    }

    /// The part a replay compares.
    pub fn settled(&self) -> Settled {
        Settled {
            kind: self.kind,
            needs_you: self.needs_you,
            playbook: self.playbook,
        }
    }
}

/// Where a verdict came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Why {
    Rule {
        rule: Rule,
    },
    Model {
        /// Cleaned: nothing invisible or reordering, at most [`WHY_NOW_MAX`] characters.
        why_now: String,
        /// The floor that kept a noise verdict visible.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raised: Option<Floor>,
    },
    Fallback {
        #[serde(flatten)]
        fallback: Fallback,
    },
}

/// The rule that settled an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Answered,
    ReviewRequested,
    Alert,
    AlertResolved,
}

/// Why the model may not hide an event: it is addressed to you.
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
    /// Your own (SPEC §10.1): it closes loops.
    Mine,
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

/// Kind, needs_you and playbook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub kind: Kind,
    pub needs_you: bool,
    pub playbook: Option<Playbook>,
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

/// What [`triage`] made of a burst.
#[derive(Debug, Clone, PartialEq)]
pub struct Triaged {
    /// In the burst's order.
    pub verdicts: Vec<(EventKey, Verdict)>,
    pub skipped: Vec<(EventKey, Skip)>,
    pub record: TriageRecord,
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
    /// A noise verdict came with a playbook, which was dropped.
    NoisePlaybookDropped { event: String, playbook: Playbook },
    /// A noise verdict said it needs you; hidden, it can't.
    NoiseNeedsYouDropped { event: String },
    /// A verdict for a ref the call didn't have, ignored. The ref is cleaned and cut.
    UnknownRef { event: String },
}

/// Triage's answer for the burst `events`, at `at`.
pub async fn triage(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    events: Vec<TriageEvent>,
    at: Timestamp,
) -> Triaged {
    triage_with_settings(inference, cfg, events, at, || None).await
}

/// A burst may be split into several model calls. Refresh between calls,
/// keeping the requested model in the record used for replay.
pub(crate) async fn triage_with_settings(
    inference: &dyn Inference,
    cfg: &TriageConfig,
    events: Vec<TriageEvent>,
    at: Timestamp,
    snapshot: impl Fn() -> Option<(String, Option<f64>)>,
) -> Triaged {
    let events = dedup(events);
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
            Ruled::Ask(floor) => asked.push((te, *floor)),
        }
        record.events.push(RecordEvent {
            id: te.key(),
            ruled,
        });
    }
    let (parts, too_large) = split(&asked, cfg);
    for id in too_large {
        verdicts.insert(id.clone(), Verdict::fallback(Fallback::TooLarge));
        record.too_large.push(id);
    }
    for part in parts {
        let (call, got) = call(inference, cfg, &part, snapshot()).await;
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

/// A call's events, with their refs and floors.
struct Part {
    items: Vec<view::TriageItem>,
    refs: Vec<CallRef>,
    floors: HashMap<String, Floor>,
}

/// `{"events":[` and `]}`.
const WRAPPER_BYTES: usize = 13;

fn item_bytes(item: &view::TriageItem) -> usize {
    data_json(item).map_or(usize::MAX, |s| s.len())
}

/// The asked events in calls of at most `max_events` and `max_bytes` of data, in the
/// burst's order; and those too large for any call.
fn split(
    asked: &[(&TriageEvent, Option<Floor>)],
    cfg: &TriageConfig,
) -> (Vec<Part>, Vec<EventKey>) {
    let max_events = cfg.max_events.max(1);
    let mut parts: Vec<Part> = Vec::new();
    let mut too_large = Vec::new();
    let mut cur: Option<(Part, usize)> = None;
    for &(te, floor) in asked {
        let mut placed = false;
        if let Some((part, bytes)) = cur.as_mut() {
            let r = format!("e{}", part.items.len() + 1);
            let item = view(te, &r);
            let n = item_bytes(&item);
            if part.items.len() < max_events
                && bytes.saturating_add(1).saturating_add(n) <= cfg.max_bytes
            {
                *bytes += 1 + n;
                push(part, item, te, floor);
                placed = true;
            }
        }
        if placed {
            continue;
        }
        let item = view(te, "e1");
        let n = item_bytes(&item);
        if WRAPPER_BYTES.saturating_add(n) > cfg.max_bytes {
            too_large.push(te.key());
            continue;
        }
        if let Some((done, _)) = cur.take() {
            parts.push(done);
        }
        let mut part = Part {
            items: Vec::new(),
            refs: Vec::new(),
            floors: HashMap::new(),
        };
        push(&mut part, item, te, floor);
        cur = Some((part, WRAPPER_BYTES + n));
    }
    if let Some((done, _)) = cur {
        parts.push(done);
    }
    (parts, too_large)
}

fn push(part: &mut Part, item: view::TriageItem, te: &TriageEvent, floor: Option<Floor>) {
    if let Some(f) = floor {
        part.floors.insert(item.r#ref.clone(), f);
    }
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
    snapshot: Option<(String, Option<f64>)>,
) -> (CallRecord, Vec<(EventKey, Verdict)>) {
    let schema = schema_for::<TriageAnswer>();
    let (model, budget) = match snapshot {
        Some((model, usd)) => (Some(model), usd.map(Budget::usd).transpose()),
        None => (cfg.model.clone(), Ok(cfg.budget)),
    };
    let mut rec = CallRecord {
        refs: part.refs.clone(),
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
        events: part.items.clone(),
    };
    let built = match Nonce::fresh().and_then(|n| prompt::build_prompt(n, &data)) {
        Ok(b) => b,
        Err(e) => {
            rec.error = Some(e.to_string());
            rec.failure = Some(Failure::Prompt);
            let (got, _) = settle(Err(Failure::Prompt), &part.refs, &part.floors);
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
                let (got, _) = settle(Err(Failure::Request), &part.refs, &part.floors);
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
    let (got, notes) = settle(read, &part.refs, &part.floors);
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
    floors: &HashMap<String, Floor>,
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
            Some([one]) => from_model(one, floors.get(&r.r#ref).copied(), &mut notes),
            Some(_) => Verdict::fallback(Fallback::Duplicated),
        };
        got.push((r.event.clone(), v));
    }
    (got, notes)
}

fn from_model(v: &schema::ModelVerdict, floor: Option<Floor>, notes: &mut Vec<Note>) -> Verdict {
    let mut kind = v.kind.into();
    let mut needs_you = v.needs_you;
    let mut playbook = v.playbook.playbook();
    let mut raised = None;
    if v.kind == ModelKind::Noise {
        // First the playbook goes, then the floor: on the model's word alone, a hidden
        // event starts nothing, and nor does one a floor raised.
        if let Some(p) = playbook.take() {
            notes.push(Note::NoisePlaybookDropped {
                event: v.event.clone(),
                playbook: p,
            });
        }
        if needs_you {
            needs_you = false;
            notes.push(Note::NoiseNeedsYouDropped {
                event: v.event.clone(),
            });
        }
        if let Some(f) = floor {
            kind = Kind::Update;
            raised = Some(f);
        }
    }
    Verdict {
        kind,
        needs_you,
        playbook,
        why: Why::Model {
            why_now: clean(&v.why_now, WHY_NOW_MAX),
            raised,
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

/// An event whose kind, needs_you or playbook came out otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    pub event: EventKey,
    pub recorded: Settled,
    pub replayed: Settled,
}

/// Sends each call of `record` again, as it was sent, and compares the verdicts. `why_now`
/// is never a difference. `cfg` gives the folder, budget and timeout; each call asks for
/// the model it asked for then.
pub async fn replay(
    record: &TriageRecord,
    inference: &dyn Inference,
    cfg: &TriageConfig,
) -> ReplayReport {
    let floors: HashMap<&EventKey, Floor> = record
        .events
        .iter()
        .filter_map(|e| match e.ruled {
            Ruled::Ask(Some(f)) => Some((&e.id, f)),
            _ => None,
        })
        .collect();
    let mut report = ReplayReport::default();
    for (i, c) in record.calls.iter().enumerate() {
        let call_floors: HashMap<String, Floor> = c
            .refs
            .iter()
            .filter_map(|r| floors.get(&r.event).map(|f| (r.r#ref.clone(), *f)))
            .collect();
        let was = match &c.output {
            Some(v) => read_answer(v).map_err(|_| Failure::Output),
            None => Err(c.failure.unwrap_or(Failure::NoOutput)),
        };
        let recorded = settle(was, &c.refs, &call_floors).0;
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
                settle(is, &c.refs, &call_floors).0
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
