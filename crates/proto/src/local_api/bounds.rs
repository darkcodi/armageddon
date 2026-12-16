//! The local API's bounds: how large each answer and push may be, and how the daemon brings one
//! within them.
//!
//! Counts alone can't bound an answer that embeds what the sources send: events, objects, diffs,
//! payloads. So each type that carries them has a `fit`, which the daemon calls before it
//! answers or pushes.
//!
//! 1. It cuts the sources' texts (titles, labels, names, an outcome's error, what a failed
//!    precondition found) to their bounds, ending in "…".
//! 2. It drops `raw` from every event: the local API never carries it.
//! 3. It drops links over [`MAX_LINK_BYTES`].
//! 4. Then, in a stated order, it leaves out whole entries until the answer is within its
//!    budget, and says what it left out: `cut`, a `*_more` count, or a page that ends sooner.
//!
//! Texts the person or an agent writes are refused over their bounds where they are made
//! (`check()`, `invalid_params` at their path), so `fit` cuts them only as a last guard.
//!
//! | Answer | Budget | Left out, in order |
//! | --- | --- | --- |
//! | [`ProposalBrief`] | [`MAX_BRIEF_BYTES`] | nothing: its texts are cut, its payload is a [`gist`] |
//! | [`Proposal`] | [`MAX_PROPOSAL_BYTES`] | the oldest context events, revisions older than the current one, charts, objects, the diff |
//! | [`Workstream`] | [`MAX_WORKSTREAM_BYTES`] | the oldest timeline items, the oldest events since you looked, the oldest notes |
//! | [`Inbox`] | [`MAX_INBOX_BYTES`] | the oldest rows, counted in `more`; then the oldest asks, counted in `asks_more` |
//! | An agents' list, a session: [`AgentList`](super::agents::AgentList), [`AgentSession`](super::agents::AgentSession) | [`MAX_PAGE_BYTES`] | the oldest ended sessions, then the oldest current ones (`current_more`); a session's oldest entries |
//! | A page: [`TimelinePage`], [`ActivityPage`], [`ProposalPage`], [`RecentPage`], [`AgentPage`](super::agents::AgentPage), [`TranscriptPage`](super::agents::transcript::TranscriptPage) | [`MAX_PAGE_BYTES`] | its oldest items, never its first: the daemon makes `next` from the last item kept |
//!
//! What a proposal never loses is its current payload, preconditions and hash, its draft and
//! its packet: all bounded where they're made, so a fit always exists.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::actions::Receipt;
use crate::error::{ErrorDetail, Problem};
use crate::events::{Actor, FieldValue, Fields, Location};
use crate::ids::Link;

use super::activity::{ActivityItem, ActivityPage, Happened};
use super::agents::asks::AskRow;
use super::events::FoundEvent;
use super::inbox::{Inbox, InboxChange, Notice, Summary};
use super::proposals::{
    Cause, Defer, MAX_REASON_CHARS, MAX_REVISIONS_SHOWN, MAX_WATCH_KINDS, MAX_WHY_NOW_CHARS,
    Proposal, ProposalBrief, ProposalPage, ProposalState, Suggestion, WatchFor, What,
};
use super::recent::{RecentCall, RecentItem, RecentPage};
use super::wire::MAX_LINE;
use super::workstreams::{
    Linked, MAX_COMMITMENT_CHARS, MAX_COMMITMENTS, MAX_DECISIONS, MAX_LINKS, MAX_NOTE_CHARS,
    MAX_NOTES, MAX_SINCE_LOOKED, MAX_TIMELINE_SHOWN, MAX_WAITING_ON, MAX_WORKSTREAMS, TimelineItem,
    TimelinePage, Workstream, WorkstreamHead, WorkstreamList,
};

/// A title, label or name, in characters: a workstream's title, a source's label, an actor's
/// names, a rule's name, a chart's title, what a failed precondition found.
pub const MAX_LABEL_CHARS: usize = 200;
/// A chart's unit, in characters.
pub const MAX_UNIT_CHARS: usize = 20;
/// A suggestion's goal, in characters.
pub const MAX_GOAL_CHARS: usize = 500;
/// The links a suggestion to start a workstream names.
pub const MAX_SUGGESTION_LINKS: usize = 10;
/// An outcome's error message in a row, in characters, and its problems.
pub const MAX_ERROR_CHARS: usize = 500;
pub const MAX_ERROR_PROBLEMS: usize = 5;
/// A link, in bytes: a longer one is left out, since a cut link leads nowhere.
pub const MAX_LINK_BYTES: usize = 2_048;
/// The sources behind that the Inbox names.
pub const MAX_BEHIND: usize = 200;

/// A gist, as compact JSON.
pub const GIST_BYTES: usize = 2_048;
/// A gist's strings, in characters, "…" included.
pub const GIST_STRING_CHARS: usize = 200;
/// A gist's lists and objects, in entries.
pub const GIST_ENTRIES: usize = 20;
/// A gist's depth: a list or object deeper than this is empty.
pub const GIST_DEPTH: usize = 4;

/// A [`ProposalBrief`] after [`ProposalBrief::fit`], as compact JSON.
pub const MAX_BRIEF_BYTES: usize = 48 * 1024;
/// A [`Proposal`] after [`Proposal::fit`].
pub const MAX_PROPOSAL_BYTES: usize = 12 * 1024 * 1024;
/// A [`Workstream`] after [`Workstream::fit`].
pub const MAX_WORKSTREAM_BYTES: usize = 12 * 1024 * 1024;
/// A page after its `fit`.
pub const MAX_PAGE_BYTES: usize = 12 * 1024 * 1024;
/// The [`Inbox`] after [`Inbox::fit`]: a line, less room for the envelope around it.
pub const MAX_INBOX_BYTES: usize = MAX_LINE - 1024 * 1024;

/// The §15.1 standard keys a workstream's link keeps, when their values aren't lists.
pub const LINK_FIELDS: &[&str] = &[
    // Tickets.
    "status",
    "priority",
    "issue_type",
    "assignee",
    "reporter",
    "project",
    "summary",
    "due",
    // Changes.
    "state",
    "draft",
    "source_branch",
    "target_branch",
    "head_sha",
    "author",
    "approvals",
    "approvals_required",
    "pipeline_status",
    // Pipelines and deployments.
    "ref",
    "sha",
    "environment",
    "version",
    // Operations.
    "severity",
    "alert_name",
    "count",
    "value",
    "threshold",
];

/// `value`'s length as compact JSON, without building it.
pub fn json_len<T: Serialize + ?Sized>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => usize::MAX,
    }
}

/// A problem at `path` when `text` is over `most` characters.
pub(crate) fn too_long(problems: &mut Vec<Problem>, path: &str, text: &str, most: usize) {
    if text.chars().nth(most).is_some() {
        problems.push(Problem::new(path, format!("at most {most} characters")));
    }
}

/// Cuts `text` to `most` characters, the last of them "…". Answers whether it cut.
pub fn cut_text(text: &mut String, most: usize) -> bool {
    if text.chars().nth(most).is_none() {
        return false;
    }
    let keep = most.saturating_sub(1);
    let end = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(at, _)| at);
    text.truncate(end);
    if most > 0 {
        text.push('…');
    }
    true
}

fn cut_opt(text: &mut Option<String>, most: usize) {
    if let Some(text) = text {
        cut_text(text, most);
    }
}

fn cut_link(link: &mut Option<Link>) {
    if link
        .as_ref()
        .is_some_and(|link| link.as_ref().len() > MAX_LINK_BYTES)
    {
        *link = None;
    }
}

fn cut_actor(actor: &mut Actor) {
    cut_text(&mut actor.name, MAX_LABEL_CHARS);
    cut_opt(&mut actor.display_name, MAX_LABEL_CHARS);
}

fn cut_location(location: &mut Location) {
    cut_text(&mut location.label, MAX_LABEL_CHARS);
    cut_link(&mut location.url);
}

fn cut_error(error: &mut ErrorDetail) {
    cut_text(&mut error.message, MAX_ERROR_CHARS);
    cut_opt(&mut error.field, MAX_LABEL_CHARS);
    error.problems.truncate(MAX_ERROR_PROBLEMS);
    for problem in &mut error.problems {
        cut_text(&mut problem.path, MAX_LABEL_CHARS);
        cut_text(&mut problem.message, MAX_LABEL_CHARS);
    }
}

fn cut_receipt(receipt: &mut Receipt) {
    cut_link(&mut receipt.url);
}

fn cut_watch(watch: &mut WatchFor) {
    watch.kinds.truncate(MAX_WATCH_KINDS);
    if let Some(by) = &mut watch.by {
        cut_actor(by);
    }
}

/// An event as the local API carries it: without `raw`.
fn strip(event: &mut FoundEvent) {
    event.event.raw = None;
}

/// Keeps at most `most` entries; answers how many it left out.
pub(crate) fn keep<T>(list: &mut Vec<T>, most: usize) -> u32 {
    let over = list.len().saturating_sub(most);
    list.truncate(most);
    u32::try_from(over).unwrap_or(u32::MAX)
}

// ---------------------------------------------------------------------------------------------
// The gist.

/// The payload cut to fit a row, within [`GIST_BYTES`] as compact JSON. Answers the gist and
/// whether anything was cut.
///
/// - Object keys are taken in JCS's order (UTF-16 code units), so the gist is the same whatever
///   order the payload's object holds them in.
/// - Strings keep [`GIST_STRING_CHARS`] characters, "…" included; lists and objects keep
///   [`GIST_ENTRIES`] entries; lists and objects deeper than [`GIST_DEPTH`] are empty.
/// - Then, walking in order, whatever would pass the byte budget is shortened to fit (a string
///   ending in "…") or left out (an entry). No marker is ever inserted, so every value keeps
///   its type, the top one included.
/// - A gist is its own gist: cutting it again changes nothing.
pub fn gist(payload: &Value) -> (Value, bool) {
    let mut was_cut = false;
    let mut budget = GIST_BYTES;
    let gist = cut_value(payload, 0, &mut budget, &mut was_cut).unwrap_or_else(|| {
        was_cut = true;
        match payload {
            Value::Array(_) => Value::Array(Vec::new()),
            Value::Object(_) => Value::Object(Map::new()),
            Value::String(_) => Value::String(String::new()),
            _ => Value::Null,
        }
    });
    (gist, was_cut)
}

/// `value` within `budget` bytes, taking what it uses from it; `None`, using nothing, when not
/// even its smallest form fits.
fn cut_value(value: &Value, depth: usize, budget: &mut usize, was_cut: &mut bool) -> Option<Value> {
    match value {
        Value::String(text) => cut_string(text, budget, was_cut).map(Value::String),
        Value::Array(items) => {
            *budget = budget.checked_sub(2)?;
            if depth >= GIST_DEPTH {
                *was_cut |= !items.is_empty();
                return Some(Value::Array(Vec::new()));
            }
            let mut kept = Vec::new();
            for item in items.iter().take(GIST_ENTRIES) {
                let comma = usize::from(!kept.is_empty());
                let Some(left) = budget.checked_sub(comma) else {
                    break;
                };
                let mut left = left;
                match cut_value(item, depth + 1, &mut left, was_cut) {
                    Some(item) => {
                        *budget = left;
                        kept.push(item);
                    }
                    None => break,
                }
            }
            *was_cut |= kept.len() < items.len();
            Some(Value::Array(kept))
        }
        Value::Object(fields) => {
            *budget = budget.checked_sub(2)?;
            if depth >= GIST_DEPTH {
                *was_cut |= !fields.is_empty();
                return Some(Value::Object(Map::new()));
            }
            let mut sorted: Vec<(&String, &Value)> = fields.iter().collect();
            sorted.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            let mut kept = Map::new();
            for (key, item) in sorted.into_iter().take(GIST_ENTRIES) {
                let head = usize::from(!kept.is_empty()) + json_len(key) + 1;
                let Some(mut left) = budget.checked_sub(head) else {
                    break;
                };
                match cut_value(item, depth + 1, &mut left, was_cut) {
                    Some(item) => {
                        *budget = left;
                        kept.insert(key.clone(), item);
                    }
                    None => break,
                }
            }
            *was_cut |= kept.len() < fields.len();
            Some(Value::Object(kept))
        }
        scalar => {
            *budget = budget.checked_sub(json_len(scalar))?;
            Some(scalar.clone())
        }
    }
}

/// The bytes a character takes in a JSON string, as serde_json escapes it.
fn escaped_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if u32::from(c) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

fn cut_string(text: &str, budget: &mut usize, was_cut: &mut bool) -> Option<String> {
    const ELLIPSIS: usize = '…'.len_utf8();
    let mut short = text.to_owned();
    *was_cut |= cut_text(&mut short, GIST_STRING_CHARS);
    let whole = 2 + short.chars().map(escaped_len).sum::<usize>();
    if whole <= *budget {
        *budget -= whole;
        return Some(short);
    }
    // The quotes and "…" must fit, or nothing of it does.
    let room = budget.checked_sub(2 + ELLIPSIS)?;
    let mut used = 0;
    let mut out = String::new();
    for c in short.chars() {
        let len = escaped_len(c);
        if used + len > room {
            break;
        }
        used += len;
        out.push(c);
    }
    out.push('…');
    *budget -= 2 + used + ELLIPSIS;
    *was_cut = true;
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// The fits.

impl ProposalBrief {
    /// Cuts its texts to their bounds and its payload to a [`gist`]: then it is at most
    /// [`MAX_BRIEF_BYTES`].
    pub fn fit(&mut self) {
        if let Some(workstream) = &mut self.workstream {
            cut_text(&mut workstream.title, MAX_LABEL_CHARS);
        }
        match &mut self.what {
            What::Action(action) => {
                let (gist, cut) = gist(&action.gist);
                action.gist = gist;
                action.gist_cut |= cut;
            }
            What::Suggestion(Suggestion::WorkstreamStart {
                title, goal, links, ..
            }) => {
                cut_text(title, MAX_LABEL_CHARS);
                cut_opt(goal, MAX_GOAL_CHARS);
                links.truncate(MAX_SUGGESTION_LINKS);
            }
            What::Suggestion(Suggestion::RuleAdd { name, .. }) => {
                cut_text(name, MAX_LABEL_CHARS);
            }
            What::Suggestion(Suggestion::BridgeSetup { .. }) => {}
        }
        if let Some(about) = &mut self.about {
            cut_actor(about);
        }
        if let Some(place) = &mut self.place {
            cut_location(place);
        }
        if let Some(
            Cause::Asked { by, .. }
            | Cause::ReviewRequested { by, .. }
            | Cause::Assigned { by, .. },
        ) = &mut self.cause
        {
            cut_actor(by);
        }
        cut_opt(&mut self.why_now, MAX_WHY_NOW_CHARS);
        match &mut self.state {
            ProposalState::Sent {
                receipt: Some(receipt),
                ..
            } => cut_receipt(receipt),
            ProposalState::Failed {
                error: Some(error), ..
            } => cut_error(error),
            ProposalState::NotSent { found, .. } => cut_opt(found, MAX_LABEL_CHARS),
            ProposalState::Deferred {
                until: Defer::Event(watch),
            } => cut_watch(watch),
            ProposalState::Hidden { rule } => {
                cut_text(&mut rule.name, MAX_LABEL_CHARS);
            }
            ProposalState::Rejected { reason, .. } => cut_opt(reason, MAX_REASON_CHARS),
            _ => {}
        }
    }
}

impl Proposal {
    /// Brings it within [`MAX_PROPOSAL_BYTES`], leaving out what the module's table says, in
    /// that order, and setting `context.cut` and `revisions_more`. Answers whether it fits, which
    /// it does whenever its payload, draft and packet are within their bounds.
    pub fn fit(&mut self) -> bool {
        self.brief.fit();
        let Some(action) = &mut self.action else {
            return json_len(self) <= MAX_PROPOSAL_BYTES;
        };
        action.context.events.iter_mut().for_each(strip);
        for chart in &mut action.context.charts {
            cut_opt(&mut chart.unit, MAX_UNIT_CHARS);
        }
        for source in &mut action.packet.sources {
            cut_link(&mut source.url);
        }
        action.revisions_more += keep(&mut action.revisions, MAX_REVISIONS_SHOWN);
        let mut total = json_len(self);
        while total > MAX_PROPOSAL_BYTES {
            let Some(action) = &mut self.action else {
                return false;
            };
            let context = &mut action.context;
            let freed = if !context.events.is_empty() {
                context.cut = true;
                json_len(&context.events.remove(0))
            } else if action.revisions.len() > 1 {
                action.revisions_more += 1;
                action.revisions.pop().map_or(0, |gone| json_len(&gone))
            } else if let Some(chart) = context.charts.pop() {
                context.cut = true;
                json_len(&chart)
            } else if let Some(object) = context.objects.pop() {
                context.cut = true;
                json_len(&object)
            } else if let Some(diff) = context.diff.take() {
                context.cut = true;
                json_len(&diff)
            } else {
                return false;
            };
            total = total.saturating_sub(freed);
            if total <= MAX_PROPOSAL_BYTES {
                total = json_len(self);
            }
        }
        true
    }
}

impl WorkstreamHead {
    pub fn fit(&mut self) {
        cut_text(&mut self.title, MAX_LABEL_CHARS);
    }
}

impl WorkstreamList {
    /// At most [`MAX_WORKSTREAMS`], the rest counted in `more`, each title cut.
    pub fn fit(&mut self) {
        self.more += keep(&mut self.workstreams, MAX_WORKSTREAMS);
        self.workstreams.iter_mut().for_each(WorkstreamHead::fit);
    }
}

fn fit_link(link: &mut Linked) {
    cut_text(&mut link.label, MAX_LABEL_CHARS);
    cut_link(&mut link.url);
    let mut fields = Fields::new();
    for (key, value) in link.fields.iter() {
        if LINK_FIELDS.contains(&key.as_ref()) && !matches!(value, FieldValue::List(_)) {
            // At most as many keys as there were: it can't be refused.
            let _ = fields.insert(key.clone(), value.clone());
        }
    }
    link.fields = fields;
}

impl TimelineItem {
    pub fn fit(&mut self) {
        match self {
            Self::Event { event } => strip(event),
            Self::Action { proposal } => proposal.fit(),
            Self::Hidden { .. } => {}
        }
    }
}

impl Workstream {
    /// Brings it within its counts and [`MAX_WORKSTREAM_BYTES`], leaving out what the module's
    /// table says, in that order, and counting it. Answers whether it fits.
    pub fn fit(&mut self) -> bool {
        self.head.fit();
        self.links.truncate(MAX_LINKS);
        self.links.iter_mut().for_each(fit_link);
        self.decisions_more += keep(&mut self.decisions, MAX_DECISIONS);
        self.decisions.iter_mut().for_each(ProposalBrief::fit);
        self.since_looked_more += keep(&mut self.since_looked, MAX_SINCE_LOOKED);
        self.since_looked.iter_mut().for_each(strip);
        self.waiting_on_more += keep(&mut self.waiting_on, MAX_WAITING_ON);
        for watch in &mut self.waiting_on {
            cut_watch(&mut watch.watch);
        }
        self.commitments_more += keep(&mut self.commitments, MAX_COMMITMENTS);
        for commitment in &mut self.commitments {
            if let Some(to) = &mut commitment.to {
                cut_actor(to);
            }
            cut_text(&mut commitment.text, MAX_COMMITMENT_CHARS);
        }
        self.notes_more += keep(&mut self.notes, MAX_NOTES);
        for note in &mut self.notes {
            cut_text(&mut note.text, MAX_NOTE_CHARS);
        }
        self.timeline_more |= keep(&mut self.timeline, MAX_TIMELINE_SHOWN) > 0;
        self.timeline.iter_mut().for_each(TimelineItem::fit);
        let mut total = json_len(self);
        while total > MAX_WORKSTREAM_BYTES {
            let freed = if let Some(item) = self.timeline.pop() {
                self.timeline_more = true;
                json_len(&item)
            } else if let Some(event) = self.since_looked.pop() {
                self.since_looked_more += 1;
                json_len(&event)
            } else if let Some(note) = self.notes.pop() {
                self.notes_more += 1;
                json_len(&note)
            } else {
                return false;
            };
            total = total.saturating_sub(freed);
            if total <= MAX_WORKSTREAM_BYTES {
                total = json_len(self);
            }
        }
        true
    }
}

/// Leaves out a page's last items, never its first, until it is within `budget`; answers how
/// many it left out.
pub(crate) fn shed<P: Serialize, T: Serialize>(
    page: &mut P,
    budget: usize,
    keep_first: usize,
    items: fn(&mut P) -> &mut Vec<T>,
) -> u32 {
    let mut dropped = 0;
    let mut total = json_len(page);
    while total > budget {
        let list = items(page);
        if list.len() <= keep_first {
            break;
        }
        let Some(gone) = list.pop() else {
            break;
        };
        dropped += 1;
        total = total.saturating_sub(json_len(&gone));
        if total <= budget {
            total = json_len(page);
        }
    }
    dropped
}

impl ProposalPage {
    /// Each row fit, then within [`MAX_PAGE_BYTES`]; answers how many rows it left out.
    pub fn fit(&mut self) -> u32 {
        self.rows.iter_mut().for_each(ProposalBrief::fit);
        shed(self, MAX_PAGE_BYTES, 1, |page| &mut page.rows)
    }
}

impl TimelinePage {
    /// Each item fit, then within [`MAX_PAGE_BYTES`]; answers how many items it left out.
    pub fn fit(&mut self) -> u32 {
        self.items.iter_mut().for_each(TimelineItem::fit);
        shed(self, MAX_PAGE_BYTES, 1, |page| &mut page.items)
    }
}

impl ActivityItem {
    pub fn fit(&mut self) {
        if let Some(workstream) = &mut self.workstream {
            cut_text(&mut workstream.title, MAX_LABEL_CHARS);
        }
        match &mut self.item {
            Happened::Action { proposal, answered } => {
                proposal.fit();
                if let Some(answered) = answered {
                    cut_actor(&mut answered.by);
                }
            }
            Happened::Disposition { proposal } => proposal.fit(),
            Happened::Event { event } => strip(event),
            Happened::Source { .. } => {}
        }
    }
}

impl ActivityPage {
    /// Each item fit, then within [`MAX_PAGE_BYTES`]; answers how many items it left out.
    pub fn fit(&mut self) -> u32 {
        self.items.iter_mut().for_each(ActivityItem::fit);
        shed(self, MAX_PAGE_BYTES, 1, |page| &mut page.items)
    }
}

impl RecentItem {
    pub fn fit(&mut self) {
        match &mut self.call {
            RecentCall::Request {
                params,
                params_cut,
                error,
                ..
            } => {
                let (gist, cut) = gist(params);
                *params = gist;
                *params_cut |= cut;
                if let Some(error) = error {
                    cut_error(error);
                }
            }
            RecentCall::Action {
                gist: payload,
                gist_cut,
                place,
                receipt,
                error,
                ..
            } => {
                let (cut_payload, cut) = gist(payload);
                *payload = cut_payload;
                *gist_cut |= cut;
                if let Some(place) = place {
                    cut_location(place);
                }
                if let Some(receipt) = receipt {
                    cut_receipt(receipt);
                }
                if let Some(error) = error {
                    cut_error(error);
                }
            }
        }
    }
}

impl RecentPage {
    /// Each item fit, then within [`MAX_PAGE_BYTES`]; answers how many items it left out.
    pub fn fit(&mut self) -> u32 {
        self.items.iter_mut().for_each(RecentItem::fit);
        shed(self, MAX_PAGE_BYTES, 1, |page| &mut page.items)
    }
}

impl Summary {
    /// At most [`MAX_BEHIND`] sources behind.
    pub fn fit(&mut self) {
        self.behind.truncate(MAX_BEHIND);
    }
}

impl Inbox {
    /// At most [`MAX_INBOX_ROWS`](super::inbox::MAX_INBOX_ROWS) rows, each fit, then within
    /// [`MAX_INBOX_BYTES`]; the rows left out are the oldest, counted in `more`.
    ///
    /// Then its asks: at most [`MAX_INBOX_ASKS`](super::inbox::MAX_INBOX_ASKS), each fit, and
    /// past the budget still, the oldest left out and counted in `asks_more`.
    pub fn fit(&mut self) {
        self.summary.fit();
        self.more += keep(&mut self.rows, super::inbox::MAX_INBOX_ROWS);
        self.rows.iter_mut().for_each(ProposalBrief::fit);
        self.asks_more += keep(&mut self.asks, super::inbox::MAX_INBOX_ASKS);
        self.asks.iter_mut().for_each(AskRow::fit);
        let dropped = shed(self, MAX_INBOX_BYTES, 0, |inbox| &mut inbox.rows);
        self.more += dropped;
        self.asks_more += shed(self, MAX_INBOX_BYTES, 0, |inbox| &mut inbox.asks);
    }
}

impl InboxChange {
    pub fn fit(&mut self) {
        match self {
            Self::Row { row } | Self::Removed { row } => row.fit(),
            Self::Summary { summary } => summary.fit(),
            Self::Ask { ask } | Self::AskRemoved { ask } => ask.fit(),
        }
    }
}

impl Notice {
    pub fn fit(&mut self) {
        match self {
            Self::About { proposal, .. } => proposal.fit(),
            Self::Asked { ask, .. } => ask.fit(),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;
    use crate::local_api::proposals::MAX_PAYLOAD_BYTES;
    use crate::local_api::topics::{Snapshot, Subscribed};

    /// A character JSON writes as six bytes (`\u0001`): the most a character of a plain text
    /// can cost.
    fn worst(chars: usize) -> String {
        "\u{1}".repeat(chars)
    }

    const T: &str = "2026-12-15T11:24:00Z";
    const ULID: &str = "01JFAX3K6Q0W8M9V2B7N4C5D1E";

    fn of<V: DeserializeOwned>(value: Value) -> V {
        serde_json::from_value(value).unwrap()
    }

    /// A ref of 512 bytes, the most there is.
    fn long_ref(tag: usize) -> String {
        let head = format!("gitlab:mr:{tag}-");
        format!("{head}{}", "a".repeat(512 - head.len()))
    }

    /// A link of [`MAX_LINK_BYTES`]: kept whole.
    fn link() -> String {
        format!("https://e/{}", "a".repeat(MAX_LINK_BYTES - 10))
    }

    fn actor() -> Value {
        json!({"id": "U".repeat(512), "name": worst(5_000), "display_name": worst(5_000)})
    }

    fn approval() -> Value {
        json!({"by": "you", "at": T, "revision": 1,
            "idempotency_key": format!("act_{ULID}"), "deadline": T})
    }

    fn error() -> Value {
        let problem = json!({"path": worst(1_000), "message": worst(1_000)});
        json!({"code": "internal", "message": worst(50_000), "field": worst(1_000),
            "retryable": true, "problems": vec![problem; 30]})
    }

    /// Every state, each with its texts far over their bounds.
    fn states() -> Vec<Value> {
        let kind = format!("{}.{}", "a".repeat(60), "b".repeat(67));
        vec![
            json!({"state": "pending"}),
            json!({"state": "counting_down", "approval": approval(), "sends_at": T}),
            json!({"state": "sending", "approval": approval(), "step": "accepted"}),
            json!({"state": "sent", "approval": approval(), "at": T, "confirmed": "bridge",
                "receipt": {"external_id": "e".repeat(512), "ref": long_ref(0), "url": link()}}),
            json!({"state": "failed", "approval": approval(), "at": T, "confirmed": "bridge",
                "error": error()}),
            json!({"state": "not_sent", "approval": approval(), "at": T,
                "precondition": "not_replied_since", "found": worst(50_000), "by": "bridge",
                "changed_at": T}),
            json!({"state": "unknown", "approval": approval(), "since": T}),
            json!({"state": "expired", "approval": approval(), "at": T}),
            json!({"state": "stale", "since": T, "changed": long_ref(1)}),
            json!({"state": "deferred", "until": {"on": "event", "subject": long_ref(2),
                "kinds": vec![kind; 40], "by": actor()}}),
            json!({"state": "hidden", "rule": {"id": format!("rule_{ULID}"), "name": worst(5_000)}}),
            json!({"state": "rejected", "at": T, "reason": worst(50_000)}),
            json!({"state": "dismissed", "at": T}),
            json!({"state": "accepted", "at": T, "workstream": format!("ws_{ULID}")}),
        ]
    }

    fn whats(payload: &Value) -> Vec<Value> {
        let links: Vec<String> = (0..30).map(long_ref).collect();
        vec![
            json!({"type": "action", "bridge": "b".repeat(40), "kind":
                format!("{}.{}", "a".repeat(60), "b".repeat(67)), "revision": 4_000_000_000u32,
                "gist": payload}),
            json!({"type": "suggestion", "suggestion": "workstream.start", "title": worst(5_000),
                "goal": worst(50_000), "links": links, "state": "next"}),
            json!({"type": "suggestion", "suggestion": "rule.add", "name": worst(5_000),
                "dismissed": 4_000_000_000u32, "since": T}),
        ]
    }

    fn brief(what: Value, state: Value) -> ProposalBrief {
        of(json!({
            "id": format!("prop_{ULID}"),
            "workstream": {"id": format!("ws_{ULID}"), "title": worst(5_000)},
            "created_at": T,
            "what": what,
            "about": actor(),
            "place": {"label": worst(5_000), "ref": long_ref(3), "url": link()},
            "cause": {"cause": "asked", "by": actor(), "at": T},
            "why_now": worst(5_000),
            "state": state,
            "needs_you": true
        }))
    }

    /// The largest brief there is: a workstream-start suggestion, failed.
    fn largest_brief() -> ProposalBrief {
        brief(whats(&json!({}))[1].clone(), states()[4].clone())
    }

    /// An event of about `kib` KiB in its fields, with a `raw` of 200 KB.
    fn event(n: usize, kib: usize) -> FoundEvent {
        let strings = kib / 4;
        let fields: Map<String, Value> = (0..strings.div_ceil(100))
            .map(|k| {
                let count = (strings - k * 100).min(100);
                (format!("k{k}"), json!(vec!["x".repeat(4_000); count]))
            })
            .collect();
        of(json!({
            "bridge": "slack",
            "event": {"id": format!("slack:msg:C0123:{n}"), "kind": "message.channel",
                "occurred_at": T, "subject": "slack:msg:C0123:1", "fields": fields,
                "raw": {"blob": "r".repeat(200_000)}},
            "observed_at": T, "received_at": T, "revised_at": T, "revision": 1
        }))
    }

    fn assert_gist(payload: &Value) -> (Value, bool) {
        let (gist, cut) = gist(payload);
        assert!(json_len(&gist) <= GIST_BYTES, "{} bytes", json_len(&gist));
        assert_eq!(
            std::mem::discriminant(&gist),
            std::mem::discriminant(payload),
            "the same type at the top"
        );
        assert_eq!(
            super::gist(&gist),
            (gist.clone(), false),
            "a gist is its own gist"
        );
        if !cut {
            assert_eq!(&gist, payload, "uncut is whole");
        }
        (gist, cut)
    }

    /// The review's shape: nothing over 200 characters, 20 entries or 4 deep, yet 1 MB.
    #[test]
    fn a_gist_is_within_its_bytes_whatever_the_shape() {
        let leaf = json!(vec!["x".repeat(120); 20]);
        let level: Map<String, Value> = (0..20)
            .map(|i| (format!("k{i:02}"), leaf.clone()))
            .collect();
        let top: Map<String, Value> = (0..20)
            .map(|i| (format!("k{i:02}"), Value::Object(level.clone())))
            .collect();
        let shaped = Value::Object(top);
        assert!(json_len(&shaped) > 950_000, "{}", json_len(&shaped));
        assert!(assert_gist(&shaped).1);

        let wide: Map<String, Value> = (0..5_000)
            .map(|i| (format!("k{i}"), json!("x".repeat(100))))
            .collect();
        assert!(assert_gist(&Value::Object(wide)).1);
        let mut deep = json!("bottom");
        for _ in 0..50 {
            deep = json!([deep]);
        }
        assert_eq!(assert_gist(&deep), (json!([[[[[]]]]]), true));
        let long = json!(vec![worst(100_000); 20]);
        let (cut, was) = assert_gist(&long);
        assert!(was);
        assert!(cut[0].as_str().unwrap().ends_with('…'));
        assert!(assert_gist(&json!(worst(100_000))).1);
    }

    #[test]
    fn a_gist_keeps_what_fits_whole_and_cuts_by_characters() {
        let small = json!({"in": "slack:msg:C0123:1", "text": "On it", "broadcast": false});
        assert_eq!(gist(&small), (small.clone(), false));
        let exact = json!("é".repeat(GIST_STRING_CHARS));
        assert_eq!(
            gist(&exact),
            (exact.clone(), false),
            "characters, not bytes"
        );
        let (cut, was) = gist(&json!("x".repeat(GIST_STRING_CHARS + 1)));
        assert!(was);
        let text = cut.as_str().unwrap();
        assert_eq!(text.chars().count(), GIST_STRING_CHARS);
        assert!(text.ends_with('…'));
        let many: Vec<u32> = (0..30).collect();
        let (cut, was) = gist(&json!({"ids": many}));
        assert!(was);
        assert_eq!(
            cut["ids"],
            json!((0..20).collect::<Vec<u32>>()),
            "no marker element"
        );
    }

    /// Keys are taken in JCS's order, UTF-16's, not in the order a map happens to hold.
    #[test]
    fn a_gist_takes_keys_in_utf16_order() {
        let mut keys: Vec<String> = (0..19).map(|i| format!("k{i:02}")).collect();
        keys.push("\u{ff61}".into()); // After U+1F600 in UTF-16, before it in UTF-8.
        keys.push("\u{1f600}".into());
        let forward: Map<String, Value> = keys.iter().map(|k| (k.clone(), json!(1))).collect();
        let backward: Map<String, Value> =
            keys.iter().rev().map(|k| (k.clone(), json!(1))).collect();
        let (one, _) = gist(&Value::Object(forward));
        let (two, _) = gist(&Value::Object(backward));
        assert_eq!(one, two);
        assert!(one.get("\u{1f600}").is_some(), "{one}");
        assert!(one.get("\u{ff61}").is_none(), "{one}");
    }

    fn any_json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::from),
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(Value::from),
            "\\PC{0,300}".prop_map(Value::String),
            "[\\x00-\\x1f\"\\\\a]{0,300}".prop_map(Value::String),
        ];
        leaf.prop_recursive(7, 3_000, 30, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..30).prop_map(Value::Array),
                prop::collection::vec(("\\PC{0,12}", inner), 0..30)
                    .prop_map(|entries| Value::Object(entries.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn any_payloads_gist_is_within_its_bytes_and_keeps_its_type(payload in any_json()) {
            assert_gist(&payload);
        }
    }

    #[test]
    fn every_brief_fits_its_bytes_in_every_state() {
        let payload = json!({"text": "x".repeat(900_000)});
        let mut largest = 0;
        for what in whats(&payload) {
            for state in states() {
                let mut brief = brief(what.clone(), state);
                brief.fit();
                let len = json_len(&brief);
                assert!(
                    len <= MAX_BRIEF_BYTES,
                    "{len} bytes: {:?}",
                    brief.state.name()
                );
                largest = largest.max(len);
            }
        }
        assert!(
            largest > MAX_BRIEF_BYTES / 2,
            "the bound is near what it needs: {largest}"
        );
        let mut brief = largest_brief();
        brief.fit();
        assert_eq!(
            brief.why_now.as_ref().map(|w| w.chars().count()),
            Some(MAX_WHY_NOW_CHARS)
        );
        assert!(brief.about.unwrap().name.ends_with('…'));
    }

    fn revision(n: u32) -> Value {
        json!({"revision": n, "payload": {"text": "x".repeat(MAX_PAYLOAD_BYTES - 11)},
            "payload_hash": "00".repeat(32), "by": {"by": "you"}, "at": T})
    }

    fn packet() -> Value {
        let source = json!({"ref": long_ref(4), "bridge": "jira", "label": worst(200),
            "note": worst(200), "at": T, "url": link()});
        json!({
            "why_now": worst(200), "summary": worst(2_000), "sources": vec![source; 20],
            "checked": vec![json!({"text": worst(2_000)}); 20], "risk": worst(2_000),
            "alternatives": vec![worst(2_000); 5],
            "provenance": {"by": "agent", "role": "drafter", "session": "ses_01JFN0000000000000DRAFTER1"},
            "prepared_at": T
        })
    }

    fn chart() -> Value {
        json!({"bridge": "splunk", "title": worst(200), "from": T, "to": T, "unit": worst(100),
            "points": vec![json!({"at": T, "value": 123_456.789}); 2_000], "threshold": 800,
            "marks": vec![json!({"at": T, "label": worst(200)}); 20]})
    }

    fn proposal(events: usize, event_kib: usize, revisions: u32) -> Proposal {
        let payload = json!({"text": "x".repeat(MAX_PAYLOAD_BYTES - 11)});
        let object = json!({"bridge": "jira", "fetched_at": T,
            "object": {"ref": "jira:issue:PAY-42", "title": "t".repeat(4 * 1024 * 1024)}});
        let diff = json!({"bridge": "gitlab", "fetched_at": T, "diff": {"head_sha": "a".repeat(40),
            "base_sha": "b".repeat(40), "files": [{"path": "src/client.rs", "status": "modified",
            "diff": "d".repeat(4 * 1024 * 1024)}]}});
        let events: Vec<FoundEvent> = (0..events).map(|n| event(n, event_kib)).collect();
        of(json!({
            "brief": serde_json::to_value(largest_brief()).unwrap(),
            "action": {
                "payload": payload,
                "preconditions": {"exists": true, "not_replied_since": T},
                "payload_hash": "00".repeat(32),
                "draft": {"base_revision": 1, "payload": payload, "saved_at": T},
                "packet": packet(),
                "context": {"events": events, "objects": vec![object; 5], "diff": diff,
                    "charts": vec![chart(); 4]},
                "revisions": (1..=revisions).rev().map(revision).collect::<Vec<_>>()
            }
        }))
    }

    /// The largest proposal there is comes within its bytes, keeping what is approved.
    #[test]
    fn the_largest_proposal_fits_and_keeps_what_is_approved() {
        let mut proposal = proposal(30, 2_048, 25);
        assert!(json_len(&proposal) > 3 * MAX_PROPOSAL_BYTES);
        let before = proposal.action.clone().unwrap();
        assert!(proposal.fit());
        assert!(json_len(&proposal) <= MAX_PROPOSAL_BYTES);
        let action = proposal.action.unwrap();
        assert_eq!(action.payload, before.payload);
        assert_eq!(action.draft, before.draft);
        assert_eq!(action.packet, before.packet);
        assert_eq!(action.preconditions, before.preconditions);
        assert_eq!(
            action.revisions[0], before.revisions[0],
            "the current revision stays"
        );
        assert!(action.context.cut);
        assert!(action.context.events.is_empty());
        assert_eq!(action.revisions.len() as u32 + action.revisions_more, 25);
    }

    /// The oldest events go first, and nothing else goes while they suffice.
    #[test]
    fn a_proposal_leaves_out_its_oldest_events_first() {
        let mut proposal = proposal(10, 2_048, 3);
        if let Some(action) = &mut proposal.action {
            action.context.objects.clear();
            action.context.diff = None;
        }
        assert!(proposal.fit());
        let action = proposal.action.unwrap();
        let ids: Vec<String> = action
            .context
            .events
            .iter()
            .map(|e| e.event.id.to_string())
            .collect();
        let kept = ids.len();
        assert!(kept > 0 && kept < 10, "{kept}");
        let newest: Vec<String> = (10 - kept..10)
            .map(|n| format!("slack:msg:C0123:{n}"))
            .collect();
        assert_eq!(ids, newest);
        assert!(
            action.context.events.iter().all(|e| e.event.raw.is_none()),
            "no raw"
        );
        assert_eq!((action.revisions.len(), action.revisions_more), (3, 0));
        assert_eq!(action.context.charts.len(), 4);
        assert!(action.context.cut);
        assert!(
            action.context.charts[0]
                .unit
                .as_ref()
                .unwrap()
                .chars()
                .count()
                <= MAX_UNIT_CHARS
        );
    }

    fn workstream() -> Workstream {
        let fields = json!({"status": "x".repeat(4_000), "approvals": 1, "labels": ["a", "b"],
            "query": "x".repeat(4_000), "custom": "y"});
        let link = json!({"ref": long_ref(5), "bridge": "jira", "label": worst(5_000),
            "url": format!("https://e/{}", "a".repeat(5_000)), "fields": fields});
        let watch = json!({"id": format!("watch_{ULID}"), "created_at": T, "watch":
            {"subject": long_ref(6), "kinds": vec!["message.thread_reply"; 40], "by": actor()}});
        let commitment = json!({"id": format!("cmt_{ULID}"), "to": actor(), "text": worst(5_000),
            "due": "2026-12-16", "created_at": T});
        let note = json!({"id": format!("note_{ULID}"), "text": worst(50_000), "by": {"by": "you"},
            "at": T});
        let decision = serde_json::to_value(largest_brief()).unwrap();
        let timeline: Vec<Value> = (0..15)
            .map(|n| match n % 2 {
                0 => json!({"item": "event", "event": event(100 + n, 2_048)}),
                _ => json!({"item": "action", "proposal": decision}),
            })
            .collect();
        let since: Vec<FoundEvent> = (0..25).map(|n| event(200 + n, 2_048)).collect();
        of(json!({
            "head": {"id": format!("ws_{ULID}"), "title": worst(5_000), "state": "doing",
                "needs_you": 3, "updated_at": T},
            "links": vec![link; 25],
            "decisions": vec![decision; 110],
            "looked_at": T,
            "since_looked": since,
            "waiting_on": vec![watch; 60],
            "commitments": vec![commitment; 60],
            "notes": vec![note; 60],
            "timeline": timeline
        }))
    }

    #[test]
    fn the_largest_workstream_fits_its_counts_and_bytes() {
        let mut workstream = workstream();
        assert!(workstream.fit());
        assert!(json_len(&workstream) <= MAX_WORKSTREAM_BYTES);
        assert_eq!(workstream.links.len(), MAX_LINKS);
        let keys: Vec<String> = workstream.links[0]
            .fields
            .iter()
            .map(|(k, _)| k.to_string())
            .collect();
        assert_eq!(
            keys,
            ["approvals", "status"],
            "only the standard keys that aren't lists"
        );
        assert_eq!(workstream.links[0].url, None, "a link too long to keep");
        assert_eq!(
            (workstream.decisions.len(), workstream.decisions_more),
            (MAX_DECISIONS, 10)
        );
        assert_eq!(
            (workstream.waiting_on.len(), workstream.waiting_on_more),
            (MAX_WAITING_ON, 10)
        );
        assert_eq!(
            (workstream.commitments.len(), workstream.commitments_more),
            (MAX_COMMITMENTS, 10)
        );
        assert_eq!(workstream.notes.len() as u32 + workstream.notes_more, 60);
        assert_eq!(
            workstream.since_looked.len() as u32 + workstream.since_looked_more,
            25
        );
        assert!(
            workstream.since_looked.len() < MAX_SINCE_LOOKED,
            "cut by bytes too"
        );
        assert!(workstream.timeline.len() <= MAX_TIMELINE_SHOWN && workstream.timeline_more);
        assert!(
            workstream
                .since_looked
                .iter()
                .all(|e| e.event.raw.is_none())
        );
    }

    /// A page of large events ends sooner, keeping its newest items and never its first alone.
    #[test]
    fn pages_end_sooner_within_their_bytes() {
        let items: Vec<Value> = (0..200)
            .map(|n| match n % 3 {
                0 => json!({"id": format!("actv_{ULID}"), "at": T,
                    "item": {"type": "event", "event": event(n, 512)}}),
                1 => json!({"id": format!("actv_{ULID}"), "at": T, "workstream":
                    {"id": format!("ws_{ULID}"), "title": worst(5_000)}, "item": {"type": "action",
                    "proposal": largest_brief(), "answered": {"by": actor(), "at": T}}}),
                _ => json!({"id": format!("actv_{ULID}"), "at": T, "item": {"type": "source",
                    "bridge": "gitlab", "lag": "degraded", "from": T}}),
            })
            .collect();
        let mut activity: ActivityPage = of(json!({"items": items}));
        let dropped = activity.fit();
        assert!(dropped > 0);
        assert_eq!(activity.items.len() as u32 + dropped, 200);
        assert!(json_len(&activity) <= MAX_PAGE_BYTES);

        let items: Vec<Value> = (0..200)
            .map(|n| json!({"item": "event", "event": event(n, 512)}))
            .collect();
        let mut timeline: TimelinePage = of(json!({"items": items}));
        let dropped = timeline.fit();
        assert!(dropped > 0 && json_len(&timeline) <= MAX_PAGE_BYTES);
        assert!(matches!(&timeline.items[0], TimelineItem::Event { event }
            if event.event.id == *"slack:msg:C0123:0"));

        let mut proposals = ProposalPage {
            rows: vec![largest_brief(); 200],
            next: None,
        };
        assert_eq!(proposals.fit(), 0, "200 briefs always fit");
        assert!(json_len(&proposals) <= MAX_PAGE_BYTES);

        let recent = json!({"at": T, "by": {"by": "agent", "role": "reviewer"}, "call": {"type":
            "action", "idempotency_key": format!("act_{ULID}"), "proposal": format!("prop_{ULID}"),
            "kind": "change.comment", "gist": {"text": "x".repeat(900_000)},
            "place": {"label": worst(5_000), "url": link()}, "status": "failed", "error": error()}});
        let mut recent: RecentPage = of(json!({"items": vec![recent; 200]}));
        assert_eq!(recent.fit(), 0, "200 calls always fit");
        assert!(json_len(&recent) <= MAX_PAGE_BYTES);
    }

    /// A thousand of the largest rows and a hundred and twenty of the largest asks come within
    /// a line: past [`MAX_INBOX_ASKS`] the oldest asks are counted in `asks_more`, then rows go,
    /// counted in `more`, and every ask kept stays.
    #[test]
    fn the_inbox_of_the_largest_rows_and_asks_is_within_a_line() {
        use crate::local_api::inbox::MAX_INBOX_ASKS;
        let mut inbox = Inbox::new(vec![largest_brief(); 1_000], 0, Summary::default());
        inbox.asks = vec![crate::local_api::agents::tests::largest_ask(); MAX_INBOX_ASKS + 20];
        inbox.fit();
        assert!(json_len(&inbox) <= MAX_INBOX_BYTES);
        assert_eq!(inbox.rows.len() as u32 + inbox.more, 1_000);
        assert_eq!(
            inbox.asks.len(),
            MAX_INBOX_ASKS,
            "asks stay while rows can go"
        );
        assert_eq!(inbox.asks_more, 20);
        let line = Subscribed::new(u64::MAX, &Snapshot::Inbox(Box::new(inbox))).unwrap();
        assert!(json_len(&line) + 64 <= MAX_LINE);
    }

    /// A thousand of the largest rows come within a line, the oldest counted in `more`.
    #[test]
    fn the_inbox_of_the_largest_rows_is_within_a_line() {
        let mut inbox = Inbox::new(vec![largest_brief(); 1_000], 0, Summary::default());
        inbox.fit();
        assert!(json_len(&inbox) <= MAX_INBOX_BYTES);
        assert_eq!(inbox.rows.len() as u32 + inbox.more, 1_000);
        let line = Subscribed::new(u64::MAX, &Snapshot::Inbox(Box::new(inbox))).unwrap();
        assert!(json_len(&line) + 64 <= MAX_LINE);
    }

    #[test]
    fn the_workstream_list_keeps_a_thousand_and_counts_the_rest() {
        let head: WorkstreamHead = of(json!({"id": format!("ws_{ULID}"), "title": worst(5_000),
            "state": "next", "updated_at": T}));
        let mut list = WorkstreamList {
            workstreams: vec![head; 1_100],
            more: 0,
        };
        list.fit();
        assert_eq!((list.workstreams.len(), list.more), (MAX_WORKSTREAMS, 100));
        assert!(
            list.workstreams
                .iter()
                .all(|h| h.title.chars().count() == MAX_LABEL_CHARS)
        );
        assert!(json_len(&list) + 64 <= MAX_LINE);
    }
}
