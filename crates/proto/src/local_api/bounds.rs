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
//! Omitted counts include any entries already left out by the store and saturate at [`u32::MAX`].
//!
//! Texts the person or an agent writes are refused over their bounds where they are made
//! (`check()`, `invalid_params` at their path), so `fit` cuts them only as a last guard.
//!
//! | Answer | Budget | Left out, in order |
//! | --- | --- | --- |
//! | [`ProposalBrief`] | [`MAX_BRIEF_BYTES`] | nothing: its texts are cut, its payload is a [`gist`] |
//! | [`Proposal`] | [`MAX_PROPOSAL_BYTES`] | the oldest context events, revisions older than the current one, charts, objects, the diff; never a push's diff (`context.push`), which is the whole change approved |
//! | [`Workstream`] | [`MAX_WORKSTREAM_BYTES`] | the oldest timeline items, the oldest events since you looked, the oldest notes |
//! | [`Inbox`] | [`MAX_INBOX_BYTES`] | the oldest rows, counted in `more`; then the oldest asks, counted in `asks_more`; then the oldest needs-you events, counted in `events_more` |
//! | An agents' list, a session: [`AgentList`](super::agents::AgentList), [`AgentSession`](super::agents::AgentSession) | [`MAX_PAGE_BYTES`] | the oldest ended sessions, then the oldest current ones (`current_more`); a session's oldest entries |
//! | [`SearchHits`] | [`MAX_SEARCH_BYTES`] for the palette, [`MAX_PAGE_BYTES`] for a section's page | its texts are cut, each event's text to a [`snippet`] around its match; then the largest section's last hit, named in `more` |
//! | [`Briefing`] | [`MAX_PAGE_BYTES`] | past [`MAX_BRIEFING_ROWS`] a list, then the largest list's last row, each counted in its list's `more` |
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
use crate::text::Text;

use super::activity::{ActivityItem, ActivityPage, Happened};
use super::agents::asks::AskRow;
use super::attention::BreakThrough;
use super::briefings::{Briefing, Listed, MAX_BRIEFING_ROWS, NeedsYou};
use super::events::FoundEvent;
use super::inbox::{Inbox, InboxChange, Notice, Summary};
use super::proposals::{
    Cause, Defer, MAX_REASON_CHARS, MAX_REVISIONS_SHOWN, MAX_WATCH_KINDS, MAX_WHY_NOW_CHARS,
    Proposal, ProposalBrief, ProposalPage, ProposalState, Suggestion, WatchFor, What,
};
use super::recent::{RecentCall, RecentItem, RecentPage};
use super::search::{MAX_MATCHED, MAX_SEARCH_BYTES, MAX_SNIPPET_CHARS, SearchHits, Section};
use super::triage::{MAX_INBOX_EVENTS, NeedsYouEvent};
use super::wire::MAX_LINE;
use super::workstreams::{
    Line, Linked, MAX_COMMITMENT_CHARS, MAX_COMMITMENTS, MAX_DECISIONS, MAX_FAILED_CHARS,
    MAX_LINKS, MAX_NOTE_CHARS, MAX_NOTES, MAX_SINCE_LOOKED, MAX_TIMELINE_SHOWN, MAX_WAITING_ON,
    MAX_WORKSTREAMS, TimelineItem, TimelinePage, Workstream, WorkstreamHead, WorkstreamList,
};

/// A title, label or name, in characters: a workstream's title, a source's label, an actor's
/// names, a rule's name, a chart's title, what a failed precondition found.
pub const MAX_LABEL_CHARS: usize = 200;
/// A chart's unit, in characters.
pub const MAX_UNIT_CHARS: usize = 20;
/// A workstream or suggestion's goal, in characters.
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

fn cut_cause(cause: &mut Cause) {
    if let Cause::Asked { by, .. }
    | Cause::ReviewRequested { by, .. }
    | Cause::Assigned { by, .. } = cause
    {
        cut_actor(by);
    }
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

/// Counts omissions on top of any entries already left out by the store.
pub(crate) fn keep_counted<T>(list: &mut Vec<T>, most: usize, more: &mut u32) {
    *more = more.saturating_add(keep(list, most));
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
        if let Some(cause) = &mut self.cause {
            cut_cause(cause);
        }
        cut_opt(&mut self.why_now, MAX_WHY_NOW_CHARS);
        if let Some(BreakThrough::DirectMessage { from }) = &mut self.breaks_through {
            cut_actor(from);
        }
        match &mut self.state {
            ProposalState::Sent {
                receipt: Some(receipt),
                ..
            } => cut_receipt(receipt),
            ProposalState::Failed {
                error: Some(error), ..
            } => cut_error(error),
            ProposalState::NotSent { found, .. } => cut_opt(found, MAX_LABEL_CHARS),
            ProposalState::Unknown { reason, .. } => {
                if let Some(text) = reason {
                    *text = crate::text::cleaned(text, MAX_LABEL_CHARS);
                    if text.is_empty() {
                        *reason = None;
                    }
                }
            }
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
        self.fit_with_budget(MAX_PROPOSAL_BYTES)
    }

    fn fit_with_budget(&mut self, budget: usize) -> bool {
        self.brief.fit();
        let Some(action) = &mut self.action else {
            return json_len(self) <= budget;
        };
        action.context.events.iter_mut().for_each(strip);
        for chart in &mut action.context.charts {
            cut_opt(&mut chart.unit, MAX_UNIT_CHARS);
        }
        for source in &mut action.packet.sources {
            cut_link(&mut source.url);
        }
        keep_counted(
            &mut action.revisions,
            MAX_REVISIONS_SHOWN,
            &mut action.revisions_more,
        );
        shed_until_fit(self, budget, |proposal| {
            let action = proposal.action.as_mut()?;
            let context = &mut action.context;
            if !context.events.is_empty() {
                context.cut = true;
                let event = context.events.remove(0);
                Some(removed(event, &context.events))
            } else if action.revisions.len() > 1 {
                pop_counted(&mut action.revisions, &mut action.revisions_more)
            } else if let Some(chart) = context.charts.pop() {
                context.cut = true;
                Some(removed(chart, &context.charts))
            } else if let Some(object) = context.objects.pop() {
                context.cut = true;
                Some(removed(object, &context.objects))
            } else {
                context.diff.take()?;
                context.cut = true;
                Some(Removed::Field)
            }
        })
    }
}

impl WorkstreamHead {
    pub fn fit(&mut self) {
        cut_text(&mut self.title, MAX_LABEL_CHARS);
        match &mut self.line {
            Some(Line::Decision { cause } | Line::Started { cause }) => cut_cause(cause),
            Some(Line::Fixing { failed, .. }) => {
                cut_text(failed, MAX_FAILED_CHARS);
            }
            Some(Line::WaitingOn { watch, .. }) => cut_watch(watch),
            Some(Line::Asks { .. } | Line::Other) | None => {}
        }
    }
}

impl WorkstreamList {
    /// At most [`MAX_WORKSTREAMS`], the rest counted in `more`, each title cut.
    pub fn fit(&mut self) {
        keep_counted(&mut self.workstreams, MAX_WORKSTREAMS, &mut self.more);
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
        self.fit_with_budget(MAX_WORKSTREAM_BYTES)
    }

    fn fit_with_budget(&mut self, budget: usize) -> bool {
        self.head.fit();
        cut_opt(&mut self.goal, MAX_GOAL_CHARS);
        self.links.truncate(MAX_LINKS);
        self.links.iter_mut().for_each(fit_link);
        keep_counted(&mut self.decisions, MAX_DECISIONS, &mut self.decisions_more);
        self.decisions.iter_mut().for_each(ProposalBrief::fit);
        keep_counted(
            &mut self.since_looked,
            MAX_SINCE_LOOKED,
            &mut self.since_looked_more,
        );
        self.since_looked.iter_mut().for_each(strip);
        keep_counted(
            &mut self.waiting_on,
            MAX_WAITING_ON,
            &mut self.waiting_on_more,
        );
        for watch in &mut self.waiting_on {
            cut_watch(&mut watch.watch);
        }
        keep_counted(
            &mut self.commitments,
            MAX_COMMITMENTS,
            &mut self.commitments_more,
        );
        for commitment in &mut self.commitments {
            if let Some(to) = &mut commitment.to {
                cut_actor(to);
            }
            cut_text(&mut commitment.text, MAX_COMMITMENT_CHARS);
        }
        keep_counted(&mut self.notes, MAX_NOTES, &mut self.notes_more);
        for note in &mut self.notes {
            cut_text(&mut note.text, MAX_NOTE_CHARS);
        }
        self.timeline_more |= keep(&mut self.timeline, MAX_TIMELINE_SHOWN) > 0;
        self.timeline.iter_mut().for_each(TimelineItem::fit);
        shed_until_fit(self, budget, |w| {
            if let Some(item) = w.timeline.pop() {
                w.timeline_more = true;
                return Some(removed(item, &w.timeline));
            }
            pop_counted(&mut w.since_looked, &mut w.since_looked_more)
                .or_else(|| pop_counted(&mut w.notes, &mut w.notes_more))
        })
    }
}

/// Leaves out a page's last items until within `budget`, keeping at least `keep_first`
/// if present. Answers how many it left out.
pub(crate) fn shed<P: Serialize, T: Serialize>(
    page: &mut P,
    budget: usize,
    keep_first: usize,
    items: fn(&mut P) -> &mut Vec<T>,
) -> u32 {
    let mut dropped = 0;
    shed_until_fit(page, budget, |page| {
        let list = items(page);
        if list.len() <= keep_first {
            return None;
        }
        pop_counted(list, &mut dropped)
    });
    dropped
}

/// Count each omission on the page itself so the size check sees the updated count.
pub(crate) fn shed_counted<P: Serialize, T: Serialize>(
    page: &mut P,
    budget: usize,
    list: fn(&mut P) -> (&mut Vec<T>, &mut u32),
) {
    shed_until_fit(page, budget, |page| {
        let (items, more) = list(page);
        pop_counted(items, more)
    });
}

/// Removing the last item can also remove the list's key and brackets.
enum Removed {
    Item(usize),
    Field,
}

fn removed<T: Serialize>(item: T, remaining: &[T]) -> Removed {
    if remaining.is_empty() {
        Removed::Field
    } else {
        Removed::Item(json_len(&item))
    }
}

fn pop_counted<T: Serialize>(list: &mut Vec<T>, more: &mut u32) -> Option<Removed> {
    let gone = list.pop()?;
    *more = more.saturating_add(1);
    Some(removed(gone, list))
}

/// Subtract each item and its comma. Measure the whole page again only when it might fit
/// or a field disappeared. A count can appear or gain a digit only a bounded number of times.
fn shed_until_fit<P: Serialize>(
    page: &mut P,
    budget: usize,
    mut pop: impl FnMut(&mut P) -> Option<Removed>,
) -> bool {
    let mut total = json_len(page);
    while total > budget {
        match pop(page) {
            None => return false,
            Some(Removed::Field) => {}
            Some(Removed::Item(bytes)) => {
                total = total.saturating_sub(bytes.saturating_add(1));
                if total > budget {
                    continue;
                }
            }
        }
        total = json_len(page);
    }
    true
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
            Happened::Rule { rule, .. } => {
                cut_text(&mut rule.name, MAX_LABEL_CHARS);
            }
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

impl NeedsYouEvent {
    pub fn fit(&mut self) {
        cut_text(&mut self.title, MAX_LABEL_CHARS);
        cut_text(&mut self.summary, MAX_GOAL_CHARS);
        cut_text(&mut self.reason, MAX_REASON_CHARS);
        cut_opt(&mut self.playbook, MAX_LABEL_CHARS);
    }
}

impl Inbox {
    /// At most [`MAX_INBOX_ROWS`](super::inbox::MAX_INBOX_ROWS) rows, each fit, then within
    /// [`MAX_INBOX_BYTES`]; the rows left out are the oldest, counted in `more`.
    ///
    /// Then its asks: at most [`MAX_INBOX_ASKS`](super::inbox::MAX_INBOX_ASKS), each fit, and
    /// past the budget still, the oldest left out and counted in `asks_more`.
    ///
    /// Then its needs-you events: at most [`MAX_INBOX_EVENTS`], each fit, and past the budget
    /// still, the oldest left out and counted in `events_more`.
    pub fn fit(&mut self) {
        self.fit_with_budget(MAX_INBOX_BYTES)
    }

    fn fit_with_budget(&mut self, budget: usize) {
        self.summary.fit();
        keep_counted(&mut self.rows, super::inbox::MAX_INBOX_ROWS, &mut self.more);
        self.rows.iter_mut().for_each(ProposalBrief::fit);
        keep_counted(
            &mut self.asks,
            super::inbox::MAX_INBOX_ASKS,
            &mut self.asks_more,
        );
        self.asks.iter_mut().for_each(AskRow::fit);
        keep_counted(&mut self.events, MAX_INBOX_EVENTS, &mut self.events_more);
        self.events.iter_mut().for_each(NeedsYouEvent::fit);
        shed_counted(self, budget, |i| (&mut i.rows, &mut i.more));
        shed_counted(self, budget, |i| (&mut i.asks, &mut i.asks_more));
        shed_counted(self, budget, |i| (&mut i.events, &mut i.events_more));
    }
}

impl InboxChange {
    pub fn fit(&mut self) {
        match self {
            Self::Row { row } | Self::Removed { row } => row.fit(),
            Self::Summary { summary } => summary.fit(),
            Self::Ask { ask } | Self::AskRemoved { ask } => ask.fit(),
            Self::Event { event } | Self::EventRemoved { event } => event.fit(),
        }
    }
}

impl Notice {
    pub fn fit(&mut self) {
        match self {
            Self::About { proposal, .. } => proposal.fit(),
            Self::Asked { ask, .. } => ask.fit(),
            Self::Health { .. } => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Search.

/// `text` cut to [`MAX_SNIPPET_CHARS`] around the first place any of `matched` occurs
/// (case-insensitively), with "…" at each end it cut, so a long message's match is in what is
/// shown. With no match in it, its start. A text within the bound is kept as it is.
pub fn snippet(text: &str, matched: &[String]) -> String {
    let count = text.chars().count();
    if count <= MAX_SNIPPET_CHARS {
        return text.to_owned();
    }
    // One lowercase character for each, so a place in the folded text is the same character's.
    let fold = |s: &str| -> String {
        s.chars()
            .map(|c| c.to_lowercase().next().unwrap_or(c))
            .collect()
    };
    let folded = fold(text);
    // When pieces start together, keep the longest one.
    let (byte, width) = matched
        .iter()
        .filter(|m| !m.is_empty())
        .filter_map(|m| folded.find(&fold(m)).map(|byte| (byte, m.chars().count())))
        .min_by_key(|&(byte, width)| (byte, std::cmp::Reverse(width)))
        .unwrap_or_default();
    let first = folded
        .get(..byte)
        .map_or(0, |before| before.chars().count());
    // Reserve both ellipses and up to a third of the room before the match.
    let room = MAX_SNIPPET_CHARS - 2;
    let lead = (room / 3).min(room.saturating_sub(width));
    let (start, end) = match first.saturating_sub(lead) {
        0 => (0, MAX_SNIPPET_CHARS - 1),
        start if start + MAX_SNIPPET_CHARS > count => (count - (MAX_SNIPPET_CHARS - 1), count),
        start => (start, start + MAX_SNIPPET_CHARS - 2),
    };
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(text.chars().skip(start).take(end - start));
    if end < count {
        out.push('…');
    }
    out
}

fn fit_matched(matched: &mut Vec<String>) {
    matched.truncate(MAX_MATCHED);
    for piece in matched {
        cut_text(piece, MAX_LABEL_CHARS);
    }
}

impl SearchHits {
    /// Cuts each hit's texts to their bounds and each event's text to a [`snippet`] around
    /// what matched, drops `raw`; then, while it is over its budget ([`MAX_SEARCH_BYTES`] for
    /// the palette, [`MAX_PAGE_BYTES`] for a `section`'s page), leaves out the last hit of the
    /// largest section and names that section in `more`.
    pub fn fit(&mut self, section: Option<Section>) {
        for hit in &mut self.workstreams {
            cut_text(&mut hit.item.title, MAX_LABEL_CHARS);
            fit_matched(&mut hit.matched);
        }
        for hit in &mut self.decisions {
            hit.item.fit();
            fit_matched(&mut hit.matched);
        }
        for hit in &mut self.events {
            strip(&mut hit.item);
            fit_matched(&mut hit.matched);
            let event = &mut hit.item.event;
            if let Some(text) = &event.text
                && text.as_str().chars().nth(MAX_SNIPPET_CHARS).is_some()
            {
                let cut = snippet(text.as_str(), &hit.matched);
                event.text = Text::try_from(cut).ok();
            }
            cut_opt(&mut event.title, MAX_LABEL_CHARS);
            cut_opt(&mut event.subject_title, MAX_LABEL_CHARS);
        }
        for hit in &mut self.people {
            cut_actor(&mut hit.actor);
            fit_matched(&mut hit.matched);
        }
        for hit in &mut self.refs {
            cut_opt(&mut hit.title, MAX_LABEL_CHARS);
            cut_link(&mut hit.link);
            if let Some(workstream) = &mut hit.workstream {
                cut_text(&mut workstream.title, MAX_LABEL_CHARS);
            }
            fit_matched(&mut hit.matched);
        }
        let budget = match section {
            None => MAX_SEARCH_BYTES,
            Some(_) => MAX_PAGE_BYTES,
        };
        const SECTIONS: [Section; 5] = [
            Section::Workstreams,
            Section::Decisions,
            Section::Events,
            Section::People,
            Section::Refs,
        ];
        shed_largest(
            self,
            budget,
            SECTIONS.len(),
            |hits, i| {
                let (section, gone) = match SECTIONS.get(i)? {
                    Section::Workstreams => {
                        (Section::Workstreams, json_len(&hits.workstreams.pop()?))
                    }
                    Section::Decisions => (Section::Decisions, json_len(&hits.decisions.pop()?)),
                    Section::Events => (Section::Events, json_len(&hits.events.pop()?)),
                    Section::People => (Section::People, json_len(&hits.people.pop()?)),
                    Section::Refs => (Section::Refs, json_len(&hits.refs.pop()?)),
                };
                if !hits.more.contains(&section) {
                    hits.more.push(section);
                    hits.more.sort();
                }
                Some(gone)
            },
            |hits| {
                vec![
                    json_len(&hits.workstreams),
                    json_len(&hits.decisions),
                    json_len(&hits.events),
                    json_len(&hits.people),
                    json_len(&hits.refs),
                ]
            },
        );
    }
}

/// Leaves out the last item of the largest of `lists` lists until `whole` is within `budget`.
/// `pop(whole, i)` leaves out list `i`'s last item, counts it, and answers its size; `sizes`
/// measures each list. Like [`shed`], it measures the whole again only when it may fit.
fn shed_largest<W: Serialize>(
    whole: &mut W,
    budget: usize,
    lists: usize,
    pop: impl Fn(&mut W, usize) -> Option<usize>,
    sizes: impl Fn(&W) -> Vec<usize>,
) {
    let mut total = json_len(whole);
    if total <= budget {
        return;
    }
    let mut each = sizes(whole);
    while total > budget {
        let largest = (0..lists)
            .filter(|&i| each.get(i).is_some_and(|&size| size > 2))
            .max_by_key(|&i| each.get(i).copied().unwrap_or(0));
        let Some(i) = largest else {
            break;
        };
        let Some(gone) = pop(whole, i) else {
            // Nothing left in it: never chosen again.
            if let Some(size) = each.get_mut(i) {
                *size = 0;
            }
            continue;
        };
        // The item and its comma.
        if let Some(size) = each.get_mut(i) {
            *size = size.saturating_sub(gone + 1);
        }
        total = total.saturating_sub(gone + 1);
        if total <= budget {
            total = json_len(whole);
            each = sizes(whole);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Briefings.

impl Briefing {
    /// At most [`MAX_BRIEFING_ROWS`] rows a list, each fit; then, while it is over
    /// [`MAX_PAGE_BYTES`], the last row of the largest list left out. Each list counts what it
    /// left out in its `more`, up to [`u32::MAX`].
    pub fn fit(&mut self) {
        limit_rows(&mut self.needs_you);
        for row in &mut self.needs_you.rows {
            match row {
                NeedsYou::Proposal { proposal } => proposal.fit(),
                NeedsYou::Ask { ask } => ask.fit(),
            }
        }
        limit_rows(&mut self.changed);
        for row in &mut self.changed.rows {
            cut_text(&mut row.workstream.title, MAX_LABEL_CHARS);
            strip(&mut row.event);
        }
        limit_rows(&mut self.promises);
        for row in &mut self.promises.rows {
            if let Some(workstream) = &mut row.workstream {
                cut_text(&mut workstream.title, MAX_LABEL_CHARS);
            }
            cut_text(&mut row.commitment.text, MAX_COMMITMENT_CHARS);
            if let Some(to) = &mut row.commitment.to {
                cut_actor(to);
            }
        }
        limit_rows(&mut self.waiting_on);
        for row in &mut self.waiting_on.rows {
            cut_text(&mut row.workstream.title, MAX_LABEL_CHARS);
            cut_watch(&mut row.watch.watch);
        }
        limit_rows(&mut self.gaps);
        limit_rows(&mut self.done);
        self.done.rows.iter_mut().for_each(ProposalBrief::fit);
        shed_largest(
            self,
            MAX_PAGE_BYTES,
            6,
            |b, i| match i {
                0 => drop_last(&mut b.needs_you),
                1 => drop_last(&mut b.changed),
                2 => drop_last(&mut b.promises),
                3 => drop_last(&mut b.waiting_on),
                4 => drop_last(&mut b.gaps),
                _ => drop_last(&mut b.done),
            },
            |b| {
                vec![
                    json_len(&b.needs_you.rows),
                    json_len(&b.changed.rows),
                    json_len(&b.promises.rows),
                    json_len(&b.waiting_on.rows),
                    json_len(&b.gaps.rows),
                    json_len(&b.done.rows),
                ]
            },
        );
    }
}

fn limit_rows<T>(list: &mut Listed<T>) {
    let dropped = keep(&mut list.rows, MAX_BRIEFING_ROWS);
    list.more = list.more.saturating_add(dropped);
}

/// Leaves out a list's last row and counts it; answers its size, `None` when it has none.
fn drop_last<T: Serialize>(list: &mut Listed<T>) -> Option<usize> {
    let gone = list.rows.pop()?;
    list.more = list.more.saturating_add(1);
    Some(json_len(&gone))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;
    use crate::local_api::briefings::BriefingsDue;
    use crate::local_api::proposals::{MAX_PAYLOAD_BYTES, MAX_PUSH_DIFF_BYTES, PushDiff};
    use crate::local_api::search::RefHit;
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
            json!({"state": "unknown", "approval": approval(), "since": T,
                "reason": worst(50_000)}),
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

    /// A push's whole diff is what is approved: shedding never takes it, and the largest one
    /// still fits beside everything else at its largest.
    #[test]
    fn the_largest_push_keeps_its_whole_diff() {
        let mut proposal = proposal(30, 2_048, 25);
        let line = |width: usize| json!({"new": 1, "text": "x".repeat(width)});
        let push = |width| {
            json!({"files": [{"path": "src/proration.rs", "status": "added",
                "new_mode": "regular", "hunks": [{"lines": [line(width)]}]}]})
        };
        let base = json_len(&push(0));
        let push: PushDiff = serde_json::from_value(push(MAX_PUSH_DIFF_BYTES - base)).unwrap();
        assert_eq!(push.check(), Ok(()));
        proposal.action.as_mut().unwrap().context.push = Some(push.clone());
        assert!(proposal.fit());
        assert!(json_len(&proposal) <= MAX_PROPOSAL_BYTES);
        let context = proposal.action.unwrap().context;
        assert_eq!(context.push, Some(push));
        assert!(context.cut, "the rest shed around it");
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

    /// A head's line, the longest of each kind, cut as a title is: its names, its failed job.
    #[test]
    fn a_heads_line_is_cut_to_its_bounds() {
        let actor = json!({"id": "U1", "name": worst(5_000), "display_name": worst(5_000)});
        let with = |line: Value| -> WorkstreamHead {
            let mut head: WorkstreamHead = of(json!({"id": format!("ws_{ULID}"), "title": "t",
                "state": "doing", "updated_at": T, "line": line,
                "agent": {"role": "coder", "state": "working"}}));
            head.fit();
            head
        };
        let fixing = with(json!({"line": "fixing", "role": "coder", "failed": worst(5_000)}));
        let Some(Line::Fixing { failed, .. }) = &fixing.line else {
            panic!("{fixing:?}")
        };
        assert_eq!(failed.chars().count(), MAX_FAILED_CHARS);
        for line in [
            json!({"line": "decision", "cause": {"cause": "asked", "by": actor, "at": T}}),
            json!({"line": "started", "cause": {"cause": "assigned", "by": actor, "at": T}}),
            json!({"line": "waiting_on", "since": T,
                "watch": {"subject": "jira:issue:OPS-7", "by": actor}}),
        ] {
            let head = with(line.clone());
            let by = match &head.line {
                Some(Line::Decision { cause } | Line::Started { cause }) => match cause {
                    Cause::Asked { by, .. } | Cause::Assigned { by, .. } => by,
                    other => panic!("{other:?}"),
                },
                Some(Line::WaitingOn { watch, .. }) => watch.by.as_ref().unwrap(),
                other => panic!("{other:?}"),
            };
            let display = by.display_name.as_deref().unwrap();
            for name in [by.name.as_str(), display] {
                assert_eq!(name.chars().count(), MAX_LABEL_CHARS, "{line}");
            }
        }
    }

    #[test]
    fn the_workstream_list_keeps_a_thousand_and_counts_the_rest() {
        let head: WorkstreamHead = of(json!({"id": format!("ws_{ULID}"), "title": worst(5_000),
            "state": "next", "updated_at": T,
            "line": {"line": "waiting_on", "since": T, "watch": {"subject": format!("jira:issue:{}", "K".repeat(480)),
                "kinds": vec!["ticket.transitioned"; MAX_WATCH_KINDS],
                "by": {"id": "U1", "name": worst(5_000), "display_name": worst(5_000)}}},
            "agent": {"role": "investigator", "state": "needs_you"}}));
        let mut list = WorkstreamList {
            workstreams: vec![head; 1_100],
            more: 0,
            done: None,
        };
        list.done = Some(crate::local_api::workstreams::DoneCount {
            count: u32::MAX,
            since: T.parse().unwrap(),
        });
        list.fit();
        assert_eq!((list.workstreams.len(), list.more), (MAX_WORKSTREAMS, 100));
        assert!(
            list.workstreams
                .iter()
                .all(|h| h.title.chars().count() == MAX_LABEL_CHARS)
        );
        assert!(json_len(&list) + 64 <= MAX_LINE);
    }

    // Two omissions at the limit, with room to spare, reaching the limit, and crossing it.
    const TWO_DROPS: [(u32, u32); 4] = [
        (u32::MAX, u32::MAX),
        (u32::MAX - 3, u32::MAX - 1),
        (u32::MAX - 2, u32::MAX),
        (u32::MAX - 1, u32::MAX),
    ];

    fn check_cap<P: Clone, T: Clone>(
        page: P,
        cap: usize,
        list: fn(&mut P) -> (&mut Vec<T>, &mut u32),
        fit: fn(&mut P),
    ) {
        for (before, after) in TWO_DROPS {
            let mut page = page.clone();
            let (items, more) = list(&mut page);
            items.resize(cap + 2, items[0].clone());
            *more = before;
            fit(&mut page);
            let (items, more) = list(&mut page);
            assert_eq!((items.len(), *more), (cap, after));
        }
    }

    fn small_row() -> ProposalBrief {
        of(json!({
            "id": format!("prop_{ULID}"), "created_at": T, "state": {"state": "pending"},
            "what": {"type": "action", "bridge": "test", "kind": "test.echo",
                "revision": 3, "gist": {}}
        }))
    }

    fn history() -> Proposal {
        let revisions: Vec<_> = (1..=3)
            .rev()
            .map(|n| {
                json!({"revision": n, "payload": {}, "payload_hash": "00".repeat(32),
                    "by": {"by": "you"}, "at": T})
            })
            .collect();
        of(json!({
            "brief": small_row(),
            "action": {
                "payload": {}, "payload_hash": "00".repeat(32),
                "packet": {"why_now": "now", "provenance": {"by": "dev"}, "prepared_at": T},
                "context": {}, "revisions": revisions
            }
        }))
    }

    #[test]
    fn omitted_revisions_at_the_cap() {
        check_cap(
            history(),
            MAX_REVISIONS_SHOWN,
            |p| {
                let a = p.action.as_mut().unwrap();
                (&mut a.revisions, &mut a.revisions_more)
            },
            |p| assert!(p.fit()),
        );
    }

    #[test]
    fn omitted_revisions_at_the_byte_budget() {
        for (before, after) in TWO_DROPS {
            let mut p = history();
            p.action.as_mut().unwrap().revisions_more = before;
            let mut expected = p.clone();
            let a = expected.action.as_mut().unwrap();
            a.revisions.truncate(1);
            a.revisions_more = after;
            assert!(p.fit_with_budget(json_len(&expected)));
            assert_eq!(p, expected);
        }
    }

    fn small_workstream() -> Workstream {
        of(json!({
            "head": {"id": format!("ws_{ULID}"), "title": "x", "state": "doing", "updated_at": T},
            "decisions": [small_row()],
            "since_looked": [{"bridge": "slack", "event": {"id": "slack:msg:C0123:1",
                "kind": "message.channel", "occurred_at": T, "subject": "slack:msg:C0123:1"},
                "observed_at": T, "received_at": T, "revised_at": T, "revision": 1}],
            "waiting_on": [{"id": format!("watch_{ULID}"), "created_at": T,
                "watch": {"subject": "slack:msg:C0123:1", "kinds": ["message.thread_reply"]}}],
            "commitments": [{"id": format!("cmt_{ULID}"), "text": "x", "due": "2026-12-16", "created_at": T}],
            "notes": [{"id": format!("note_{ULID}"), "text": "x", "by": {"by": "you"}, "at": T}]
        }))
    }

    #[test]
    fn omitted_workstreams_at_the_cap() {
        let list = WorkstreamList {
            workstreams: vec![small_workstream().head],
            more: 0,
            done: None,
        };
        check_cap(
            list,
            MAX_WORKSTREAMS,
            |w| (&mut w.workstreams, &mut w.more),
            WorkstreamList::fit,
        );
    }

    #[test]
    fn omitted_decisions_at_the_cap() {
        check_cap(
            small_workstream(),
            MAX_DECISIONS,
            |w| (&mut w.decisions, &mut w.decisions_more),
            |w| assert!(w.fit()),
        );
    }

    #[test]
    fn omitted_events_at_the_cap() {
        check_cap(
            small_workstream(),
            MAX_SINCE_LOOKED,
            |w| (&mut w.since_looked, &mut w.since_looked_more),
            |w| assert!(w.fit()),
        );
    }

    #[test]
    fn omitted_watches_at_the_cap() {
        check_cap(
            small_workstream(),
            MAX_WAITING_ON,
            |w| (&mut w.waiting_on, &mut w.waiting_on_more),
            |w| assert!(w.fit()),
        );
    }

    #[test]
    fn omitted_commitments_at_the_cap() {
        check_cap(
            small_workstream(),
            MAX_COMMITMENTS,
            |w| (&mut w.commitments, &mut w.commitments_more),
            |w| assert!(w.fit()),
        );
    }

    #[test]
    fn omitted_notes_at_the_cap() {
        check_cap(
            small_workstream(),
            MAX_NOTES,
            |w| (&mut w.notes, &mut w.notes_more),
            |w| assert!(w.fit()),
        );
    }

    #[test]
    fn omitted_events_at_the_byte_budget() {
        for (before, after) in TWO_DROPS {
            let mut expected = small_workstream();
            expected.since_looked_more = after;
            expected.timeline_more = true;
            let mut w = expected.clone();
            w.timeline_more = false;
            w.timeline
                .push(of(json!({"item": "hidden", "count": 1, "at": T})));
            w.since_looked_more = before;
            w.since_looked.resize(3, w.since_looked[0].clone());
            assert!(w.fit_with_budget(json_len(&expected)));
            assert_eq!(w, expected);
        }
    }

    #[test]
    fn omitted_notes_at_the_byte_budget() {
        for (before, after) in TWO_DROPS {
            let mut w = small_workstream();
            let mut expected = w.clone();
            expected.since_looked.clear();
            expected.since_looked_more = 1;
            expected.notes_more = after;
            w.notes_more = before;
            w.notes.resize(3, w.notes[0].clone());
            assert!(w.fit_with_budget(json_len(&expected)));
            assert_eq!(w, expected);
        }
    }

    #[test]
    fn omitted_events_can_empty_the_list_without_costing_a_note() {
        let mut w = small_workstream();
        w.since_looked_more = u32::MAX;
        let mut expected = w.clone();
        expected.since_looked.clear();
        assert!(w.fit_with_budget(json_len(&expected)));
        assert_eq!(w, expected);
    }

    #[test]
    fn omitted_context_can_empty_the_list_without_costing_a_revision() {
        let mut p = history();
        let action = p.action.as_mut().unwrap();
        action.revisions_more = u32::MAX;
        action.context.cut = true;
        let expected = p.clone();
        p.action.as_mut().unwrap().context.events = small_workstream().since_looked;
        assert!(p.fit_with_budget(json_len(&expected)));
        assert_eq!(p, expected);
    }

    fn small_inbox() -> Inbox {
        let mut inbox = Inbox::new(vec![small_row()], 0, Summary::default());
        inbox.asks.push(of(
            json!({"id": format!("ask_{ULID}"), "session": format!("ses_{ULID}"),
            "role": "coder", "asked_at": T, "what": {"ask": "question", "question": "go?"},
            "state": {"state": "waiting"}}),
        ));
        inbox
    }

    #[test]
    fn omitted_rows_at_the_cap() {
        check_cap(
            small_inbox(),
            crate::local_api::inbox::MAX_INBOX_ROWS,
            |i| (&mut i.rows, &mut i.more),
            Inbox::fit,
        );
    }

    #[test]
    fn omitted_asks_at_the_cap() {
        check_cap(
            small_inbox(),
            crate::local_api::inbox::MAX_INBOX_ASKS,
            |i| (&mut i.asks, &mut i.asks_more),
            Inbox::fit,
        );
    }

    #[test]
    fn omitted_rows_at_the_byte_budget() {
        for (before, after) in TWO_DROPS {
            let mut expected = small_inbox();
            expected.more = after;
            let mut inbox = expected.clone();
            inbox.more = before;
            inbox.rows.resize(3, small_row());
            inbox.fit_with_budget(json_len(&expected));
            assert_eq!(inbox, expected);
        }
    }

    #[test]
    fn omitted_asks_at_the_byte_budget() {
        for (before, after) in TWO_DROPS {
            let mut inbox = small_inbox();
            let mut expected = inbox.clone();
            expected.rows.clear();
            expected.more = 1;
            expected.asks_more = after;
            inbox.asks_more = before;
            inbox.asks.resize(3, inbox.asks[0].clone());
            inbox.fit_with_budget(json_len(&expected));
            assert_eq!(inbox, expected);
        }
    }

    #[test]
    fn omitted_inbox_counts_are_included_before_shedding_asks() {
        let mut inbox = small_inbox();
        inbox.rows[0].why_now = Some("keep".into());
        let mut expected = inbox.clone();
        expected.more = 2;
        inbox.rows.push(small_row());
        // Two rows would fit with a byte to spare if the first omission were free.
        let budget = json_len(&inbox) + 1;
        inbox.rows.push(small_row());
        inbox.fit_with_budget(budget);
        assert_eq!(inbox, expected);
        inbox.fit_with_budget(budget);
        assert_eq!(inbox, expected);
    }

    #[test]
    fn omitted_asks_include_the_new_count_in_the_budget() {
        let mut inbox = small_inbox();
        inbox.rows.clear();
        let mut expected = inbox.clone();
        expected.asks_more = 2;
        inbox.asks.resize(2, inbox.asks[0].clone());
        let budget = json_len(&inbox) + 1;
        inbox.asks.push(inbox.asks[0].clone());
        inbox.fit_with_budget(budget);
        assert_eq!(inbox, expected);
    }

    #[test]
    fn omitted_rows_at_both_limits_in_one_fit() {
        use crate::local_api::inbox::MAX_INBOX_ROWS;
        let mut expected = small_inbox();
        expected.rows.resize(MAX_INBOX_ROWS - 1, small_row());
        expected.more = u32::MAX;
        let mut inbox = expected.clone();
        inbox.rows.resize(MAX_INBOX_ROWS + 1, small_row());
        inbox.more = u32::MAX - 1;
        inbox.fit_with_budget(json_len(&expected));
        assert_eq!(inbox.more, expected.more);
        assert_eq!(inbox.rows.len(), expected.rows.len());
        assert_eq!(inbox.asks, expected.asks);
    }

    fn small_needs_you_event() -> NeedsYouEvent {
        of(json!({
            "bridge": "slack",
            "event_id": "slack:msg:C0123:1",
            "event_revision": 1,
            "occurred_at": T,
            "triaged_at": T,
            "subject": "slack:msg:C0123:1",
            "title": "Direct question",
            "summary": "Can you check PAY-42?",
            "reason": "Needs your decision"
        }))
    }

    #[test]
    fn omitted_inbox_events_at_the_cap() {
        let mut inbox = small_inbox();
        inbox.events.push(small_needs_you_event());
        check_cap(
            inbox,
            MAX_INBOX_EVENTS,
            |i| (&mut i.events, &mut i.events_more),
            Inbox::fit,
        );
    }

    #[test]
    fn omitted_inbox_events_at_the_byte_budget() {
        for (before, after) in TWO_DROPS {
            let mut inbox = small_inbox();
            inbox.events.push(small_needs_you_event());
            let mut expected = inbox.clone();
            expected.rows.clear();
            expected.more = 1;
            expected.asks.clear();
            expected.asks_more = 1;
            expected.events_more = after;
            inbox.events_more = before;
            inbox.events.resize(3, small_needs_you_event());
            inbox.fit_with_budget(json_len(&expected));
            assert_eq!(inbox, expected);
        }
    }

    #[test]
    fn needs_you_event_fit_cuts_overlong_text_fields() {
        let mut event = small_needs_you_event();
        event.title = "t".repeat(MAX_LABEL_CHARS + 10);
        event.summary = "s".repeat(MAX_GOAL_CHARS + 10);
        event.reason = "r".repeat(MAX_REASON_CHARS + 10);
        event.playbook = Some("p".repeat(MAX_LABEL_CHARS + 10));
        let mut change = InboxChange::Event {
            event: Box::new(event),
        };
        change.fit();
        let InboxChange::Event { event } = change else {
            panic!();
        };
        assert_eq!(event.title.chars().count(), MAX_LABEL_CHARS);
        assert_eq!(event.summary.chars().count(), MAX_GOAL_CHARS);
        assert_eq!(event.reason.chars().count(), MAX_REASON_CHARS);
        assert_eq!(
            event.playbook.as_deref().map(|p| p.chars().count()),
            Some(MAX_LABEL_CHARS)
        );
    }

    // M5.

    #[test]
    fn a_text_within_the_snippet_is_kept_whole() {
        let text = "é".repeat(MAX_SNIPPET_CHARS);
        assert_eq!(snippet(&text, &["zz".into()]), text);
    }

    #[test]
    fn a_snippet_is_cut_around_its_first_match_whatever_its_case() {
        let pieces = |text: &str| ["nothing".to_owned(), "pay-42".to_owned(), text.to_owned()];
        let text = format!(
            "{}PAY-42{}PAY-42{}",
            "a".repeat(1_000),
            "b".repeat(50),
            "c".repeat(1_000)
        );
        let cut = snippet(&text, &pieces("ccc"));
        assert_eq!(cut.chars().count(), MAX_SNIPPET_CHARS);
        let lead = (MAX_SNIPPET_CHARS - 2) / 3;
        assert_eq!(
            cut,
            format!(
                "…{}PAY-42{}PAY-42{}…",
                "a".repeat(lead),
                "b".repeat(50),
                "c".repeat(MAX_SNIPPET_CHARS - 2 - lead - 62)
            )
        );
        // At the start: no "…" before it.
        let text = format!("Pay-42{}", "b".repeat(1_000));
        let cut = snippet(&text, &pieces("zz"));
        assert_eq!(cut, format!("Pay-42{}…", "b".repeat(MAX_SNIPPET_CHARS - 7)));
        // Near the start, within the lead: from the start.
        let text = format!("{}PAY-42{}", "a".repeat(lead), "b".repeat(1_000));
        assert!(snippet(&text, &pieces("zz")).starts_with('a'));
        let text = format!("{}PAY-42{}", "a".repeat(lead + 1), "b".repeat(1_000));
        assert_eq!(
            snippet(&text, &pieces("zz")),
            format!(
                "…{}…",
                text.chars()
                    .skip(1)
                    .take(MAX_SNIPPET_CHARS - 2)
                    .collect::<String>()
            )
        );
        // At the end: the last characters, no "…" after them.
        let text = format!("{}PAY-42", "é".repeat(1_000));
        let cut = snippet(&text, &pieces("zz"));
        assert_eq!(cut, format!("…{}PAY-42", "é".repeat(MAX_SNIPPET_CHARS - 7)));
        // No match: its start.
        let text = "ö".repeat(1_000);
        assert_eq!(
            snippet(&text, &[]),
            format!("{}…", "ö".repeat(MAX_SNIPPET_CHARS - 1))
        );
        assert_eq!(snippet(&text, &["".into()]), snippet(&text, &[]));
        // An empty piece matches nowhere: the cut is around the piece that does.
        let text = format!("{}PAY-42{}", "a".repeat(1_000), "b".repeat(1_000));
        assert_eq!(
            snippet(&text, &["".into(), "pay-42".into()]),
            snippet(&text, &["pay-42".into()])
        );
        assert!(snippet(&text, &["".into(), "pay-42".into()]).contains("PAY-42"));
    }

    #[test]
    fn a_snippet_keeps_the_whole_first_match_at_the_label_limit() {
        let piece = "é".repeat(MAX_LABEL_CHARS);
        let text = format!("{}{piece}{}", "a".repeat(400), "b".repeat(400));
        for matched in [vec![piece.clone()], vec!["é".into(), piece.clone()]] {
            let cut = snippet(&text, &matched);
            assert_eq!(cut.chars().count(), MAX_SNIPPET_CHARS);
            assert!(cut.starts_with('…') && cut.ends_with('…'));
            assert!(cut.contains(&piece));
        }
    }

    #[test]
    fn a_snippet_counts_characters_whose_lowercase_is_longer() {
        // 'İ' is two bytes, its lowercase three: the match is still found where it is.
        let text = format!("{}PAY-42{}", "İ".repeat(500), "b".repeat(500));
        let cut = snippet(&text, &["pay-42".into()]);
        let lead = (MAX_SNIPPET_CHARS - 2) / 3;
        assert!(
            cut.starts_with(&format!("…{}PAY-42", "İ".repeat(lead))),
            "{cut}"
        );
    }

    fn found_event(text: &str) -> Value {
        json!({"bridge": "slack", "event": {"id": "slack:msg:C0123:1", "kind": "message.channel",
            "occurred_at": T, "subject": "slack:msg:C0123:1", "text": text, "title": worst(5_000), "subject_title": worst(5_000),
            "raw": {"blob": "r".repeat(1_000)}},
            "observed_at": T, "received_at": T, "revised_at": T, "revision": 1})
    }

    #[test]
    fn a_search_hit_is_cut_to_its_bounds_and_its_event_to_a_snippet() {
        let long = format!("{}PAY-42{}", "a".repeat(30_000), "b".repeat(30_000));
        let matched: Vec<String> = (0..MAX_MATCHED + 1).map(|_| worst(5_000)).collect();
        let mut hits: SearchHits = of(json!({
            "workstreams": [{"item": {"id": format!("ws_{ULID}"), "title": worst(5_000),
                "state": "next", "updated_at": T}, "matched": matched}],
            "decisions": [{"item": largest_brief(), "matched": ["PAY-42"]}],
            "events": [{"item": found_event(&long), "matched": ["PAY-42"]}],
            "people": [{"bridge": "slack", "actor": actor(), "last_seen": T, "matched": []}],
            "refs": [{"ref": long_ref(4), "bridge": "jira", "title": worst(5_000),
                "link": format!("https://e/{}", "a".repeat(MAX_LINK_BYTES)),
                "workstream": {"id": format!("ws_{ULID}"), "title": worst(5_000)},
                "matched": []}],
        }));
        hits.fit(None);
        let hit = &hits.workstreams[0];
        assert_eq!(hit.matched.len(), MAX_MATCHED);
        assert!(
            hit.matched
                .iter()
                .all(|m| m.chars().count() == MAX_LABEL_CHARS)
        );
        assert_eq!(hit.item.title.chars().count(), MAX_LABEL_CHARS);
        let mut brief = largest_brief();
        brief.fit();
        assert_eq!(hits.decisions[0].item, brief);
        let event = &hits.events[0].item.event;
        assert_eq!(event.raw, None);
        let text = event
            .text
            .as_ref()
            .map(|t| t.as_str().to_owned())
            .unwrap_or_default();
        assert_eq!(text, snippet(&long, &["PAY-42".into()]));
        assert!(text.contains("PAY-42"));
        assert_eq!(
            event.title.as_ref().map(|t| t.chars().count()),
            Some(MAX_LABEL_CHARS)
        );
        assert_eq!(
            event.subject_title.as_ref().map(|t| t.chars().count()),
            Some(MAX_LABEL_CHARS)
        );
        assert_eq!(hits.people[0].actor.name.chars().count(), MAX_LABEL_CHARS);
        let r = &hits.refs[0];
        assert_eq!(
            r.title.as_ref().map(|t| t.chars().count()),
            Some(MAX_LABEL_CHARS)
        );
        assert_eq!(r.link, None);
        assert_eq!(
            r.workstream.as_ref().map(|w| w.title.chars().count()),
            Some(MAX_LABEL_CHARS)
        );
        assert!(hits.more.is_empty());
        // Fit again, it is as it was.
        let before = hits.clone();
        hits.fit(None);
        assert_eq!(hits, before);
    }

    #[test]
    fn the_palette_sheds_its_largest_sections_last_hits_and_says_so() {
        let hit = |n| json!({"item": event(n, 100), "matched": ["x"]});
        let events: Vec<Value> = (0..20).map(hit).collect();
        let briefs = vec![json!({"item": largest_brief(), "matched": []}); 5];
        let mut hits: SearchHits = of(json!({"events": events, "decisions": briefs}));
        let section_page = hits.clone();
        hits.fit(None);
        assert!(json_len(&hits) <= MAX_SEARCH_BYTES, "{}", json_len(&hits));
        assert!(hits.events.len() < 20);
        assert_eq!(hits.decisions.len(), 5, "the smaller section is kept whole");
        assert_eq!(hits.more, [Section::Events]);
        // The first hits are kept, in their order.
        assert!(
            hits.events
                .iter()
                .enumerate()
                .all(|(n, h)| h.item.event.id.as_str() == format!("slack:msg:C0123:{n}"))
        );
        // One hit over: one shed. Within: none.
        let mut one: SearchHits = of(json!({"events": [hit(0)]}));
        one.fit(None);
        let size = json_len(&one);
        assert!(size < MAX_SEARCH_BYTES);
        // A section's page has the page's budget.
        let mut page = section_page;
        page.fit(Some(Section::Events));
        assert_eq!((page.events.len(), page.more.len()), (20, 0));
        assert!(json_len(&page) <= MAX_PAGE_BYTES);
    }

    /// One event's hit, its fields padded so the answer is exactly `bytes`.
    fn padded(bytes: usize) -> SearchHits {
        let with = |strings: &[String]| -> SearchHits {
            // At most 100 strings a list.
            let fields: Map<String, Value> = strings
                .chunks(100)
                .enumerate()
                .map(|(k, chunk)| (format!("k{k}"), json!(chunk)))
                .collect();
            let item = json!({"bridge": "slack", "event": {"id": "slack:msg:C0123:1",
                "kind": "message.channel", "occurred_at": T, "subject": "slack:msg:C0123:1",
                "fields": fields},
                "observed_at": T, "received_at": T, "revised_at": T, "revision": 1});
            of(json!({"events": [{"item": item, "matched": []}]}))
        };
        let full = "x".repeat(4_000);
        let mut n = bytes / full.len();
        let mut strings = loop {
            let mut strings = vec![full.clone(); n];
            strings.push(String::new());
            if json_len(&with(&strings)) <= bytes {
                break strings;
            }
            n -= 1;
        };
        let short = bytes - json_len(&with(&strings));
        assert!(short <= 4_096, "{short}");
        strings.pop();
        strings.push("x".repeat(short));
        let hits = with(&strings);
        assert_eq!(json_len(&hits), bytes);
        hits
    }

    #[test]
    fn the_palette_at_its_budget_is_left_whole_and_a_byte_over_sheds() {
        let mut hits = padded(MAX_SEARCH_BYTES);
        let at = hits.clone();
        hits.fit(None);
        assert_eq!(hits, at);
        let mut over = padded(MAX_SEARCH_BYTES + 1);
        over.fit(None);
        assert_eq!(over.events.len(), 0);
        assert_eq!(over.more, [Section::Events]);
    }

    /// Naming a section in `more` costs bytes the estimate doesn't count: when the estimate
    /// says it fits, the answer is measured again, and sheds on while it doesn't.
    #[test]
    fn the_palette_measures_again_when_its_estimate_says_it_fits() {
        let titled = |chars: usize| -> RefHit {
            of(
                json!({"ref": "jira:issue:A-1", "bridge": "jira", "title": "t".repeat(chars),
                "matched": []}),
            )
        };
        let last = titled(MAX_LABEL_CHARS);
        let shed = json_len(&last) + 1;
        let more = r#","more":["refs"]"#.len();
        // Leaving `last` out leaves 5 bytes, fewer than `more` costs.
        let target = MAX_SEARCH_BYTES + shed - 5;
        let mut refs = vec![titled(MAX_LABEL_CHARS)];
        let with = |refs: &[RefHit]| -> SearchHits {
            let mut all = refs.to_vec();
            all.push(last.clone());
            SearchHits {
                refs: all,
                ..SearchHits::default()
            }
        };
        // Refs of 100 characters, each the same size, up to the target or one past it.
        let each = json_len(&titled(100)) + 1;
        let room = target - json_len(&with(&refs));
        refs.extend(vec![titled(100); room.div_ceil(each)]);
        let over = json_len(&with(&refs)) - target;
        assert!(over < MAX_LABEL_CHARS, "{over}");
        refs[0] = titled(MAX_LABEL_CHARS - over);
        let mut hits = with(&refs);
        assert_eq!(json_len(&hits), target);
        assert!(target - shed + more > MAX_SEARCH_BYTES);
        hits.fit(None);
        assert!(json_len(&hits) <= MAX_SEARCH_BYTES, "{}", json_len(&hits));
        assert_eq!(hits.refs.len(), refs.len() - 1, "two shed");
        assert_eq!(hits.more, [Section::Refs]);
    }

    fn morning(rows: usize, event_kib: usize) -> Briefing {
        let gap = json!({"bridge": "splunk", "from": T, "to": T});
        let changed: Vec<Value> = (0..rows)
            .map(|n| {
                json!({"workstream": {"id": format!("ws_{ULID}"), "title": worst(5_000)},
                "event": event(n, event_kib), "agent": "coder"})
            })
            .collect();
        of(json!({
            "kind": "morning", "at": T, "since": T,
            "needs_you": {"rows": vec![json!({"type": "proposal",
                "proposal": largest_brief()}); rows]},
            "changed": {"rows": changed},
            "promises": {"rows": vec![json!({"commitment": {"id": format!("cmt_{ULID}"),
                "to": actor(), "text": worst(5_000), "due": "2026-12-16", "created_at": T}});
                rows]},
            "waiting_on": {"rows": vec![json!({"workstream": {"id": format!("ws_{ULID}"),
                "title": worst(5_000)}, "watch": {"id": format!("watch_{ULID}"),
                "watch": {"subject": long_ref(5), "kinds": vec!["a.b"; 40], "by": actor()},
                "created_at": T}}); rows]},
            "gaps": {"rows": vec![gap; rows]},
            "done": {"rows": vec![largest_brief(); rows]},
        }))
    }

    #[test]
    fn a_briefing_keeps_a_hundred_rows_a_list_and_counts_the_rest() {
        let mut at = morning(MAX_BRIEFING_ROWS, 0);
        at.fit();
        assert_eq!(at.gaps.rows.len(), MAX_BRIEFING_ROWS);
        assert_eq!(at.gaps.more, 0);
        let mut over = morning(MAX_BRIEFING_ROWS + 1, 0);
        over.fit();
        for (rows, more) in [
            (over.needs_you.rows.len(), over.needs_you.more),
            (over.changed.rows.len(), over.changed.more),
            (over.promises.rows.len(), over.promises.more),
            (over.waiting_on.rows.len(), over.waiting_on.more),
            (over.gaps.rows.len(), over.gaps.more),
            (over.done.rows.len(), over.done.more),
        ] {
            assert_eq!((rows, more), (MAX_BRIEFING_ROWS, 1));
        }
        // Each row cut to its bounds.
        let promise = &over.promises.rows[0].commitment;
        assert_eq!(promise.text.chars().count(), MAX_COMMITMENT_CHARS);
        let watch = &over.waiting_on.rows[0].watch.watch;
        assert_eq!(watch.kinds.len(), MAX_WATCH_KINDS);
        assert_eq!(
            over.waiting_on.rows[0].workstream.title.chars().count(),
            MAX_LABEL_CHARS
        );
        assert_eq!(over.changed.rows[0].event.event.raw, None);
        let before = over.clone();
        over.fit();
        assert_eq!(over, before);
    }

    #[test]
    fn a_briefing_saturates_the_count_of_rows_left_out() {
        let mut b = morning(MAX_BRIEFING_ROWS + 2, 0);
        b.gaps.rows.pop();
        b.gaps.more = u32::MAX;
        b.needs_you.more = u32::MAX - 1;
        b.changed.more = u32::MAX;
        b.promises.more = u32::MAX - 1;
        b.waiting_on.more = u32::MAX;
        b.done.more = u32::MAX - 3;
        b.fit();
        assert_eq!(b.gaps.rows.len(), MAX_BRIEFING_ROWS);
        assert_eq!(b.gaps.more, u32::MAX);
        assert_eq!(b.needs_you.more, u32::MAX);
        assert_eq!(b.changed.more, u32::MAX);
        assert_eq!(b.promises.more, u32::MAX);
        assert_eq!(b.waiting_on.more, u32::MAX);
        assert_eq!(b.done.more, u32::MAX - 1);
    }

    #[test]
    fn a_briefing_over_its_bytes_sheds_its_largest_lists_last_rows() {
        let mut briefing = morning(MAX_BRIEFING_ROWS, 200);
        let before = briefing.changed.total() + briefing.done.total();
        briefing.fit();
        assert!(
            json_len(&briefing) <= MAX_PAGE_BYTES,
            "{}",
            json_len(&briefing)
        );
        assert!(briefing.changed.more > 0);
        assert_eq!(briefing.changed.total() + briefing.done.total(), before);
        let line =
            Subscribed::new(u64::MAX, &Snapshot::Briefings(BriefingsDue::default())).unwrap();
        assert!(json_len(&line) < MAX_LINE);
    }

    #[test]
    fn a_direct_messages_sender_is_cut_with_its_row() {
        let mut brief = largest_brief();
        brief.breaks_through = Some(of(json!({"rule": "direct_message", "from": actor()})));
        brief.fit();
        let Some(BreakThrough::DirectMessage { from }) = &brief.breaks_through else {
            panic!("{:?}", brief.breaks_through);
        };
        assert_eq!(from.name.chars().count(), MAX_LABEL_CHARS);
        assert!(json_len(&brief) <= MAX_BRIEF_BYTES);
    }

    #[test]
    fn an_unknown_states_reason_is_cleaned_and_cut_with_its_row() {
        let mut brief = largest_brief();
        brief.state = of(json!({
            "state": "unknown",
            "approval": approval(),
            "since": T,
            "reason": format!("Permission denied\r\n\u{202E}{}", "x".repeat(MAX_LABEL_CHARS + 50))
        }));
        brief.fit();
        let ProposalState::Unknown {
            reason: Some(reason),
            ..
        } = &brief.state
        else {
            panic!("{:?}", brief.state);
        };
        assert_eq!(reason.chars().count(), MAX_LABEL_CHARS);
        assert!(reason.ends_with('…'));
        assert!(!reason.contains('\u{202E}'));
        assert!(!reason.contains('\n'));
        assert!(json_len(&brief) <= MAX_BRIEF_BYTES);

        // Control/whitespace-only reason becomes None and is omitted on the wire.
        brief.state = of(json!({
            "state": "unknown",
            "approval": approval(),
            "since": T,
            "reason": " \u{202E}\r\n\t "
        }));
        brief.fit();
        assert!(matches!(
            brief.state,
            ProposalState::Unknown { reason: None, .. }
        ));
    }
}
