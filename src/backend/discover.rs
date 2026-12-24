//! The Sorting Hat at work on a review: the search in the stored events, which runs on a thread of
//! its own, then a turn of its agent for each search and each request, and what it may look up at
//! the services in between. All that it leaves are drafts, see `review`.
use super::*;
use crate::{
    discovery::{self, Activity, By, Candidate, Discovery, Draft, Found, Goal, Purpose, Reason},
    discovery::{Rule, Stage},
    event,
    history::Progress,
    related::{self, Clue, Group, Limits},
    splunk,
};
use armageddon_agents::mcp::catalogue::{ProposeGuideline, ReviewEdit, ReviewOperation, WorkState};
use armageddon_proto::text::cleaned;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use workspace::{clip_text, current, stale};

/// The task of a turn that begins with a search in the stored events.
const SEARCH: &str = "Make drafts from the candidates of this new search. Drafts that are there already stay as they are: add to them only what is new.";
/// How long a turn from before a restart waits for the bridges that it may ask, in seconds.
const RETURN: Time = 30;
/// Turns for reviews at once. They have room of their own beside all others.
const TURNS: usize = 3;
const CHANGED: &str = "The drafts have changed since you last saw them, so nothing of this was done. Look at them as they are now, and make an edit that fits.";
pub(super) const READS_ONLY: &str =
    "The Sorting Hat only looks things up. It can't act on a service, and it can't propose to.";
const DRAFTS_ONLY: &str = "In a review only its drafts can be changed.";

/// What one search or request may ask of the services.
const LOOKUPS: usize = 30;
const MINUTES: Time = 15;
const BYTES: usize = 600 * 1024;

/// The JSON of a review in a tool's answer, from which Claude Code takes only so much.
const ROOM: usize = 44 * 1024;
/// The texts of all candidates in the message that begins a search.
const TIMELINES: usize = 140 * 1024;
/// Lines of `Discovery::missing`.
const NOTES: usize = 30;
const CANDIDATES: usize = 100;

/// What a search in the stored events has to say while it runs.
pub(super) enum News {
    /// It goes through so many events.
    Reading(usize),
    Found(Look),
}
/// What it has found.
#[derive(Default)]
pub(super) struct Look {
    found: Found,
    candidates: Vec<Candidate>,
    explored: Vec<String>,
    missing: Vec<String>,
    /// There is nothing that an agent could make a draft of, or look up.
    nothing: bool,
    /// All that the agent gets of it.
    data: Value,
}

fn date(at: Time) -> String {
    use chrono::{Datelike, Local, TimeZone};
    let day = Local.timestamp_opt(at, 0).single();
    let this = Local::now().year();
    day.map_or_else(String::new, |day| {
        let form = if day.year() == this {
            "%b %-d"
        } else {
            "%b %-d, %Y"
        };
        day.format(form).to_string()
    })
}
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}
fn state_name(a: Activity) -> &'static str {
    match a {
        Activity::Ongoing => "ongoing",
        Activity::Uncertain => "uncertain",
        Activity::Inactive => "inactive",
        Activity::Completed => "completed",
    }
}
fn activity(state: WorkState) -> Activity {
    match state {
        WorkState::Ongoing => Activity::Ongoing,
        WorkState::Uncertain => Activity::Uncertain,
        WorkState::Inactive => Activity::Inactive,
        WorkState::Completed => Activity::Completed,
    }
}
/// An item as people call it: PAY-421, group/project!12.
fn item_name(name: &str) -> String {
    let mut parts = name.splitn(3, ':');
    let (system, kind) = (parts.next().unwrap_or_default(), parts.next());
    match (system, kind, parts.next()) {
        ("slack", Some("msg"), _) => "a Slack thread".into(),
        ("sentry", _, Some(key)) => format!("Sentry issue {}", cleaned(key, 60)),
        (_, _, Some(key)) => cleaned(key, 120),
        _ => cleaned(name, 120),
    }
}

// ---- The search ----

fn events<'a>(s: &'a State, d: &'a Discovery) -> impl Iterator<Item = &'a Event> {
    s.events.iter().filter(|e| d.covers(e) && !event::gone(e))
}
fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}
fn limits(stream: Option<Id>) -> Limits {
    Limits {
        stream,
        events: 200,
        groups: 30,
        ..Default::default()
    }
}

/// The turn of an agent for a review, after the search in the stored events if it begins with one.
/// `state` is the workspace as it was when the turn began.
pub(super) fn run(
    task: Task,
    mut input: AgentInput,
    state: Arc<State>,
    sessions: &std::path::Path,
    cancel: &AtomicBool,
    tx: &Sender<Update>,
) -> Result<agents::Turn, String> {
    if task.prompt == SEARCH {
        let id = task.review.ok_or("Missing review")?;
        let d = state.discovery(id).ok_or("Missing review")?;
        let tell = |news| {
            let sent = tx.send(Update::Search(task.id, Box::new(news)));
            sent.map_err(|_| "Stopped")
        };
        let _ = tx.try_send(Update::Progress(task.id, "Searching stored events".into()));
        tell(News::Reading(events(&state, d).count()))?;
        let mut found = look(&state, d, now());
        if cancel.load(Ordering::Acquire) {
            return Err("Stopped".into());
        }
        let (data, nothing) = (std::mem::take(&mut found.data), found.nothing);
        input.review["review"]["missing"] = json!(found.missing);
        tell(News::Found(found))?;
        if nothing {
            return Ok(agents::Turn {
                output: AgentOutput::default(),
                patch: None,
                allowed: Default::default(),
            });
        }
        if let (Value::Object(all), Value::Object(data)) = (&mut input.review, data) {
            all.extend(data);
        }
    }
    drop(state);
    claude::run(task, input, sessions, cancel, tx)
}

/// Searches the stored events for what a review is about. Only reads.
fn look(s: &State, d: &Discovery, at: Time) -> Look {
    let events: Vec<&Event> = events(s, d).collect();
    let related = d.purpose != Purpose::Work;
    let mut look = match d.purpose {
        Purpose::Work => work(s, d, &events, at),
        Purpose::Related(stream) => {
            // Without any words of the person, those of its workstream's name say what it is about.
            let mut clue = Clue::read(&d.request, at);
            if clue.words.is_empty()
                && let Some(w) = stream.and_then(|id| s.stream(id))
            {
                clue.words = Clue::read(&w.name, at).words;
            }
            let found = related::find(events.iter().copied(), &clue, &limits(stream));
            belongings(s, d, found)
        }
    };
    look.found.events = events.len();
    look.found.connecting = true;
    let mut missing = s.coverage(d, at);
    missing.append(&mut look.missing);
    if look.nothing || related && look.candidates.is_empty() {
        missing.insert(0, s.searched(d, events.len(), at));
    }
    look.missing = missing;
    look
}

/// The person's own work, as candidate projects.
fn work(s: &State, d: &Discovery, events: &[&Event], at: Time) -> Look {
    let all = || events.iter().copied();
    let work = related::groups(all(), at.min(d.to), &limits(None));
    let stored: BTreeSet<&str> = all().flat_map(own_names).collect();
    let named = work.groups.iter().flat_map(|g| &g.refs);
    let unknown = named.filter(|name| !stored.contains(name.as_str()));
    let (look_up, mut missing) = s.leads(d, unknown.cloned());
    missing.extend(work.cut);

    let first = d.candidates.last().map_or(1, |c| c.id + 1);
    let room = TIMELINES / work.groups.len().max(1);
    let mut candidates = vec![];
    let mut rows = vec![];
    for (id, g) in (first..).zip(work.groups) {
        rows.push(s.candidate(d, id, Some(&g), &g.events, room));
        candidates.push(Candidate {
            id,
            events: g.events,
        });
    }
    let mut data = json!({"candidates": rows, "look_up": look_up});
    let loose = work
        .loose
        .iter()
        .filter_map(|id| splunk::event(&s.events, *id));
    let loose = related::timeline(loose, 10 * 1024);
    if !loose.is_empty() {
        data["loose"] = json!(loose);
    }
    Look {
        found: found(s, &candidates),
        nothing: candidates.is_empty() && loose.is_empty(),
        candidates,
        explored: vec![],
        missing,
        data,
    }
}
/// What belongs to a clue, as one candidate.
fn belongings(s: &State, d: &Discovery, result: related::Found) -> Look {
    let (look_up, mut missing) = s.leads(d, result.missing);
    missing.extend(result.cut);
    let id = d.candidates.last().map_or(1, |c| c.id + 1);
    let mut candidates = vec![];
    let mut rows = vec![];
    if !result.matches.is_empty() {
        rows.push(s.candidate(d, id, None, &result.matches, 36 * 1024));
        candidates.push(Candidate {
            id,
            events: result.matches,
        });
    }
    let mut data = json!({"candidates": rows, "look_up": look_up});
    let mut nothing = candidates.is_empty() && look_up.is_empty();
    if candidates.is_empty() {
        // The services can still know more than what is stored.
        let search_in = s.searchable(d);
        nothing &= search_in.is_empty();
        data["search_in"] = json!(search_in);
    }
    Look {
        found: found(s, &candidates),
        nothing,
        candidates,
        explored: result.explored,
        missing,
        data,
    }
}
/// How an event itself and its item are called.
fn own_names(e: &Event) -> impl Iterator<Item = &str> {
    let v = &e.data.target["v1"];
    let names = [&v["id"], &v["subject"], &e.data.target["object"]];
    let names = names.into_iter().filter_map(Value::as_str);
    names.chain([e.data.key.as_str()])
}
/// How much of the candidates is sure.
fn found(s: &State, candidates: &[Candidate]) -> Found {
    let rows = candidates.iter().flat_map(|c| &c.events).filter(|r| r.sure);
    let events = rows.filter_map(|r| splunk::event(&s.events, r.event));
    let counts = related::counts(events);
    Found {
        changes: counts.changes,
        messages: counts.messages,
        tickets: counts.tickets,
        alerts: counts.alerts,
        ..Default::default()
    }
}

/// What the tool of a review finds for a clue, on a snapshot of the workspace.
pub(super) fn find(s: &State, review: Id, text: &str) -> Result<Look, String> {
    let d = s.discovery(review).ok_or("This review is gone.")?;
    let clue = Clue::read(text, now());
    let mut found = related::find(events(s, d), &clue, &limits(None));
    // What its workstream has already, or what the person took out of it, is no news.
    if let Purpose::Related(Some(stream)) = d.purpose {
        let event = |r: &Reason| splunk::event(&s.events, r.event);
        let new = |r: &Reason| event(r).is_some_and(|e| related::is_new_to(e, stream));
        found.matches.retain(new);
    }
    Ok(belongings(s, d, found))
}

impl State {
    /// A candidate as its agent gets it, in about `room` bytes: a project as what happened in it,
    /// and the matches of a clue one by one.
    fn candidate(
        &self,
        d: &Discovery,
        id: Id,
        group: Option<&Group>,
        rows: &[Reason],
        mut room: usize,
    ) -> Value {
        let get = |r: &Reason| splunk::event(&self.events, r.event);
        let sure = || rows.iter().filter(|r| r.sure).filter_map(get);
        let mut row = json!({"candidate": id, "events": rows.len()});
        if sure().next().is_some() {
            row["holds"] = json!(related::counts(sure()).to_string());
        }
        let list = |r: &Reason| {
            let e = get(r)?;
            let mut row = json!({"event": e.id, "at": review::dated(e.data.at),
                "what": event::snippet(e), "why": r.why});
            if r.sure {
                row["sure"] = json!(true);
            }
            Some(row)
        };
        if let Some(g) = group {
            row["title"] = json!(g.title);
            row["state"] = json!(state_name(g.activity));
            row["state_because"] = json!(g.why);
            row["refs"] = g.refs.iter().take(12).cloned().collect();
            row["timeline"] = json!(related::timeline(sure(), room.clamp(2048, 24 * 1024)));
            let possible = rows.iter().filter(|r| !r.sure).filter_map(list);
            let possible: Vec<_> = possible.take(30).collect();
            if !possible.is_empty() {
                row["possible"] = json!(possible);
            }
            if g.left_out > 0 {
                row["more"] = json!(g.left_out);
            }
        } else {
            let matches = rows.iter().filter_map(list).take_while(|row| {
                let size = event::size(row) + 1;
                let fits = size <= room;
                room = room.saturating_sub(size);
                fits
            });
            let matches: Vec<_> = matches.collect();
            if matches.len() < rows.len() {
                row["more"] = json!(rows.len() - matches.len());
            }
            row["matches"] = json!(matches);
        }
        let mut places = std::collections::BTreeMap::<Id, usize>::new();
        // Words alone make nothing sure, but what they lead to can have its place already.
        let all = rows.iter().filter(|r| r.sure || group.is_none());
        for id in all.filter_map(get).flat_map(|e| &e.links) {
            *places.entry(*id).or_default() += 1;
        }
        let places = places.into_iter().filter_map(|(id, n)| {
            let w = self.stream(id).filter(|w| !w.archived)?;
            Some(json!({"id": id, "name": w.name, "events": n}))
        });
        let places: Vec<_> = places.collect();
        if !places.is_empty() {
            row["workstreams"] = json!(places);
        }
        // What an earlier search has brought into the drafts, and what was taken out of them.
        let ids: BTreeSet<Id> = rows.iter().map(|r| r.event).collect();
        let has = |draft: &Draft| {
            let rows = draft.evidence.iter();
            rows.filter(|row| ids.contains(&row.event)).count()
        };
        let drafts = d.drafts.iter().map(|draft| (draft, has(draft)));
        let drafts = drafts.filter(|(_, n)| *n > 0);
        let drafts = drafts.map(|(draft, n)| json!({"draft": draft.id, "events": n}));
        let drafts: Vec<_> = drafts.collect();
        if !drafts.is_empty() {
            row["in_drafts"] = json!(drafts);
        }
        let removed = removed(d);
        let removed = removed.iter().find(|draft| 2 * has(draft) > ids.len());
        if let Some(draft) = removed {
            row["was_removed"] = json!(draft.title);
        }
        row
    }

    /// References of which nothing is stored: those that a bridge can be asked for, with the
    /// bridges, and what to tell the person about the others.
    fn leads(
        &self,
        d: &Discovery,
        names: impl IntoIterator<Item = String>,
    ) -> (Vec<Value>, Vec<String>) {
        let (mut rows, mut lost, mut seen) = (vec![], vec![], BTreeSet::new());
        let mut off = BTreeSet::new();
        for name in names {
            if !seen.insert(name.clone()) {
                continue;
            }
            let system = name.split(':').next().unwrap_or_default();
            let its = self.connections.iter().filter(|c| {
                d.looks_at(c.id) && protocol::system(c).eq_ignore_ascii_case(system) && c.enabled
            });
            let reads = |c: &&Connection| {
                let mut kinds = ["object", "thread"].iter();
                kinds.any(|k| Self::withheld(c, &Change::Read((*k).into())).is_none())
            };
            let bridges = its.clone().filter(reads).filter(|c| protocol::ready(c));
            let bridges: Vec<_> = bridges.map(|c| bridge(c.id)).collect();
            if !bridges.is_empty() {
                rows.push(json!({"ref": name, "bridges": bridges}));
            } else {
                lost.push(item_name(&name));
                off.extend(its.filter(|c| !reads(c)).map(|c| self.bridge_name(c.id)));
            }
        }
        rows.truncate(30);
        lost.dedup();
        let more = lost.len().saturating_sub(5);
        lost.truncate(5);
        if more > 0 {
            lost.push(plural(more, "more item"));
        }
        let mut notes = vec![];
        if !lost.is_empty() {
            notes.push(format!("Nothing is stored about {}.", list(&lost)));
        }
        if !off.is_empty() {
            let off: Vec<_> = off.into_iter().collect();
            notes.push(format!("Lookups are turned off for {}.", list(&off)));
        }
        (rows, notes)
    }

    /// The bridges of a review that can be searched for something that isn't stored.
    fn searchable(&self, d: &Discovery) -> Vec<String> {
        let search = Change::Read("search".into());
        let its = self.connections.iter().filter(|c| d.looks_at(c.id));
        let its = its.filter(|c| protocol::ready(c) && Self::withheld(c, &search).is_none());
        its.map(|c| bridge(c.id)).collect()
    }

    fn bridge_name(&self, id: Id) -> String {
        self.connection(id).map_or("A bridge".into(), |c| {
            if c.name.trim().is_empty() {
                c.source.name().into()
            } else {
                cleaned(&c.name, 60)
            }
        })
    }

    /// Where a search looked that has found nothing.
    fn searched(&self, d: &Discovery, events: usize, at: Time) -> String {
        let its = self.connections.iter().filter(|c| d.looks_at(c.id));
        let its: Vec<_> = its.map(|c| self.bridge_name(c.id)).collect();
        let places = if its.is_empty() {
            "your bridges".into()
        } else {
            list(&its)
        };
        let when = if d.from > 0 {
            format!(" since {}", date(d.from.min(at)))
        } else {
            String::new()
        };
        match (events, d.purpose) {
            (0, _) => format!("There are no events from {places}{when}."),
            (n, Purpose::Work) => format!(
                "Nothing in {} from {places}{when} shows work of yours that belongs together.",
                plural(n, "event")
            ),
            (n, _) => format!(
                "Nothing in {} from {places}{when} matches this.",
                plural(n, "event")
            ),
        }
    }

    /// Which parts of its period a review can't see, because they were never imported.
    fn coverage(&self, d: &Discovery, at: Time) -> Vec<String> {
        let mut notes = vec![];
        let its = self.connections.iter().filter(|c| d.looks_at(c.id));
        for c in its.filter(|c| c.wire.is_some()) {
            let (summary, name) = (c.import_summary(at), self.bridge_name(c.id));
            let going_on = match summary.state {
                Progress::Running(_) => Some(format!("{name} is still importing older events.")),
                Progress::Waiting => {
                    Some(format!("{name} hasn't finished importing older events."))
                }
                _ => None,
            };
            let first = summary.from.or(summary.sort_from);
            if let Some(first) = first.filter(|first| *first > d.from && *first < d.to) {
                notes.push(format!("{name} has nothing from before {}.", date(first)));
            }
            notes.extend(going_on);
            let gaps = summary.places.iter().flat_map(|place| {
                let gaps = place.gaps.iter();
                let inside = gaps.filter(|gap| gap.window.from < d.to && d.from < gap.window.to);
                inside.map(move |gap| (place, gap))
            });
            let gaps: Vec<_> = gaps.collect();
            for (place, gap) in gaps.iter().take(3) {
                let (from, to) = (date(gap.window.from), date(gap.window.to));
                let when = if from == to {
                    format!("on {from}")
                } else {
                    format!("from {from} to {to}")
                };
                let place = cleaned(&place.label, 60);
                let why = cleaned(gap.why.trim_end_matches('.'), 160);
                notes.push(format!("{name} has a gap {when} in {place}: {why}."));
            }
            if gaps.len() > 3 {
                notes.push(format!(
                    "{name} has {}.",
                    plural(gaps.len() - 3, "more gap")
                ));
            }
        }
        notes
    }
}
fn bridge(id: Id) -> String {
    format!("connection-{id}")
}
/// Drafts that somebody took out of the review, and that no other draft has taken in.
fn removed(d: &Discovery) -> Vec<&Draft> {
    let known: BTreeSet<Id> = d.drafts.iter().map(|d| d.id).collect();
    let kept: BTreeSet<Id> = d
        .drafts
        .iter()
        .flat_map(|d| d.evidence.iter().map(|row| row.event))
        .collect();
    let (mut gone, mut seen) = (vec![], BTreeSet::new());
    for draft in d.undo.iter().rev().flat_map(|step| &step.drafts) {
        let elsewhere = draft.evidence.iter().any(|row| kept.contains(&row.event));
        if !known.contains(&draft.id) && !elsewhere && seen.insert(draft.id) {
            gone.push(draft);
        }
    }
    gone
}

// ---- The turns ----

impl Engine {
    /// The next turn for a review that can start. Two of one review never run together, as they
    /// go on with the same session.
    pub(super) fn next_review_turn(&self) -> Option<Id> {
        let tasks = self.state.tasks.iter().filter(|t| t.review.is_some());
        let running: Vec<_> = tasks
            .clone()
            .filter(|t| self.jobs.contains_key(&t.id))
            .map(|t| t.review)
            .collect();
        if running.len() >= TURNS {
            return None;
        }
        let mut waiting = tasks.filter(|t| t.status == "Queued" && !running.contains(&t.review));
        waiting.find(|t| !self.awaits_bridges(t)).map(|t| t.id)
    }
    /// After a restart the bridges need a moment to sign in. Until then an agent couldn't ask them
    /// for anything.
    fn awaits_bridges(&self, t: &Task) -> bool {
        let (at, last) = self.started;
        let review = t.review.and_then(|id| self.state.discovery(id));
        t.id <= last
            && now() < at + RETURN
            && review.is_some_and(|d| {
                let mut its = self.state.connections.iter().filter(|c| d.looks_at(c.id));
                its.any(|c| c.enabled && !c.account.is_empty() && !protocol::ready(c))
            })
    }
}

impl State {
    /// Begins a new search. What an earlier one has found gives way, and its drafts stay.
    pub(super) fn begin_search(&mut self, id: Id) -> Result<(), String> {
        let d = self.begin(id)?;
        d.stage = Stage::Searching;
        d.unfinished.clear();
        d.found = Found::default();
        d.missing.clear();
        self.queue(0, "Discover", SEARCH.into(), vec![]).review = Some(id);
        Ok(())
    }

    /// A search or request begins, and with it the limits for lookups. What was looked up for an
    /// earlier one can be looked up again, as it can be another by now.
    fn begin(&mut self, id: Id) -> Result<&mut Discovery, String> {
        let began = (self.next, now());
        let d = self.review_mut(id)?;
        d.began = began;
        d.explored.clear();
        Ok(d)
    }
    /// Ends the present search, if there is one. However many edits the first drafts of a review
    /// took, they are where the person begins.
    pub(super) fn end_search(&mut self, id: Id, stage: Stage) {
        let mut turns = self.tasks.iter().rev();
        let search = turns.find(|t| t.review == Some(id) && t.prompt == SEARCH);
        let search = search.map_or(0, |t| t.id);
        let Ok(d) = self.review_mut(id) else { return };
        if d.stage == Stage::Searching {
            let mut before = d.undo.iter().flat_map(|step| &step.order);
            if before.all(|draft| *draft > search) {
                d.undo.clear();
            }
        }
        d.stage = stage;
    }

    /// Has the Sorting Hat answer what the person says about the drafts.
    pub(super) fn ask_about_review(&mut self, id: Id, text: String) -> Result<(), String> {
        // Only while no turn runs does a review show what has failed. If they ask for something
        // else then, they go on without it.
        let seen = self.review_turn(id).is_none();
        let d = self.begin(id)?;
        if seen {
            d.unfinished.clear();
            if matches!(d.stage, Stage::Failed(_)) {
                d.stage = Stage::Ready;
            }
        }
        let waits = |t: &&mut Task| {
            t.review == Some(id)
                && t.status == "Queued"
                && t.prompt != SEARCH
                && t.bridge_reply.is_none()
        };
        // Two messages in a row are one request.
        if let Some(t) = self.tasks.iter_mut().find(waits) {
            t.prompt.push_str("\n\n");
            t.prompt.push_str(&text);
        } else {
            self.queue(0, "Discover", text, vec![]).review = Some(id);
        }
        Ok(())
    }

    /// Tries again what failed or was stopped, or else the whole search. A turn that had answers
    /// to lookups gets them again, unless the request that they are for is repeated as well.
    pub(super) fn retry_review(&mut self, id: Id) -> Result<(), String> {
        let d = self.review_mut(id)?;
        let again = std::mem::take(&mut d.unfinished);
        // A second click finds nothing left to repeat.
        current(!again.is_empty() || matches!(d.stage, Stage::Failed(_)))?;
        d.stage = Stage::Ready;
        let turns = self.tasks.iter().filter(|t| again.contains(&t.id));
        let turns = turns.map(|t| (t.clone(), self.asked_by(t)));
        let turns: Vec<_> = turns
            .filter(|(t, first)| t.id == first.id || !again.contains(&first.id))
            .map(|(t, first)| (t, first.prompt == SEARCH))
            .collect();
        if turns.is_empty() || turns.iter().any(|(t, _)| t.prompt == SEARCH) {
            self.begin_search(id)?;
        }
        for (t, for_search) in turns {
            if t.prompt == SEARCH {
                continue;
            }
            if t.bridge_reply.is_none() {
                self.ask_about_review(id, t.prompt)?;
                continue;
            }
            let d = self.begin(id)?;
            if for_search {
                d.stage = Stage::Searching;
            }
            let next = self.queue(t.stream, &t.role, t.prompt, t.events);
            next.review = t.review;
            next.session = t.session;
            next.bridge_reply = t.bridge_reply;
            next.more_replies = t.more_replies;
        }
        Ok(())
    }
    /// The turn that began what this one goes on with. A turn with the answer to a lookup goes on
    /// for the one that has asked for it.
    fn asked_by<'a>(&'a self, t: &'a Task) -> &'a Task {
        let mut first = t;
        while let Some(before) = first.bridge_reply.and_then(|reply| {
            let lookup = self.proposals.iter().find(|p| p.answer == Some(reply))?;
            let mut turns = self.tasks.iter();
            turns.find(|t| Some(t.id) == lookup.requester && t.id < first.id)
        }) {
            first = before;
        }
        first
    }

    /// What a search says. One that was stopped in the meantime has nothing to say any more.
    pub(super) fn searched_for(&mut self, turn: Id, news: News) {
        let mut tasks = self.tasks.iter();
        let task = tasks.find(|t| t.id == turn && !terminal(&t.status));
        let Some(d) = task
            .and_then(|t| t.review)
            .and_then(|id| self.review_mut(id).ok())
        else {
            return;
        };
        match news {
            News::Reading(events) => d.found.events = events,
            News::Found(look) => {
                d.found = look.found;
                d.missing = look.missing;
                d.missing.truncate(NOTES);
                d.candidates = look.candidates;
                d.explored.extend(look.explored);
                if look.nothing {
                    d.found.connecting = false;
                    d.stage = Stage::Ready;
                }
            }
        }
    }

    /// The end of a turn for a review. What it has to say goes to the talk there.
    pub(super) fn review_answered(
        &mut self,
        t: &Task,
        id: Id,
        output: AgentOutput,
    ) -> Result<String, String> {
        let d = self.review_mut(id)?;
        if let Some(session) = output.lead_session {
            d.session = Some(session.clone());
            let mut tasks = self.tasks.iter_mut();
            if let Some(row) = tasks.find(|row| row.id == t.id) {
                row.session.get_or_insert(session);
            }
        }
        let text = clip_text(&output.text, discovery::REQUEST);
        if !text.is_empty() {
            self.review_remark(id, false, text)?;
        }
        Ok(output.text)
    }
    /// A turn that failed. Its review says why, and keeps the drafts that it has. That holds until
    /// the person has seen it, also if another turn waits and does well.
    pub(super) fn review_failed(&mut self, id: Id, turn: Id, why: String) {
        if let Ok(d) = self.review_mut(id) {
            d.unfinished.push(turn);
            self.end_search(id, Stage::Failed(why));
        }
    }

    /// Ends each search that nothing goes on with. The coordinator does this after every change to
    /// turns and lookups.
    pub(super) fn settle_reviews(&mut self) {
        if !self.reviews.iter().any(Discovery::open) {
            return;
        }
        // A lookup that can't be made any more, such as one of a bridge that was removed. Its
        // agent still waits for an answer.
        let revoked = |p: &Proposal| {
            let gone = matches!(p.change, Change::Read(_))
                && (p.stream, &p.status, p.answer) == (0, &Status::Superseded, None);
            let asked = |t: &&Task| Some(t.id) == p.requester;
            let turn = self.tasks.iter().find(asked).filter(|_| gone);
            turn.is_some_and(|t| {
                let review = t.review.and_then(|id| self.discovery(id));
                t.status != "Stopped" && review.is_some_and(Discovery::open)
            })
        };
        let revoked: Vec<_> = (0..self.proposals.len())
            .filter(|idx| revoked(&self.proposals[*idx]))
            .collect();
        for idx in revoked {
            let why = self.proposals[idx].note.clone();
            self.lookup_failed(idx, &why);
            self.bridge_reply(
                idx,
                format!("This lookup isn't possible any more. {why}. Go on without it."),
            );
        }
        let searching = self.reviews.iter().filter(|d| d.stage == Stage::Searching);
        let searching: Vec<_> = searching.map(|d| d.id).collect();
        for id in searching {
            let mut turns = self.tasks.iter().rev();
            let last = turns.find(|t| t.review == Some(id));
            if last.is_none_or(|t| t.status == "Interrupted") || self.review_busy(id) {
                continue;
            }
            self.end_search(id, Stage::Ready);
            // The agent asks for a clue, and the person sees where it looked.
            let bare = |d: &&Discovery| d.drafts.is_empty() && d.rules.is_empty();
            if let Some(d) = self.discovery(id).filter(bare) {
                let looked = self.searched(d, d.found.events, now());
                if let Ok(d) = self.review_mut(id)
                    && !d.missing.contains(&looked)
                {
                    d.missing.insert(0, looked);
                    d.missing.truncate(NOTES);
                }
            }
        }
    }

    /// Where the messages about a lookup belong: the review that it is for, or the chat.
    pub(super) fn thread(&self, p: &Proposal) -> Id {
        self.review_of(p).unwrap_or(p.stream)
    }
}

// ---- Lookups at the services ----

impl State {
    /// How a lookup is remembered, so that it isn't made twice for one review.
    fn lookup_key(&self, p: &Proposal) -> String {
        let (Change::Read(kind), Some((id, item))) = (&p.change, self.place(p)) else {
            return String::new();
        };
        let what = if item.is_empty() || kind == "search" {
            p.body.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            item
        };
        format!("{kind} {} {}", bridge(id), what.to_lowercase())
    }
    /// A lookup in the person's words.
    fn lookup_name(&self, p: &Proposal) -> String {
        let Change::Read(kind) = &p.change else {
            return "a lookup".into();
        };
        let item = self.place(p).map(|(_, item)| item_name(&item));
        let item = item.unwrap_or_default();
        match kind.as_str() {
            "search" => format!("the search for “{}”", cleaned(&p.body, 80)),
            "thread" => format!("the discussion of {item}"),
            "change.diff" => format!("the changes of {item}"),
            "object" => item,
            kind => format!("the answer to {}", cleaned(kind, 60)),
        }
    }
    /// Notes something that a review couldn't look at.
    fn note_missing(&mut self, id: Id, note: String) {
        if let Ok(d) = self.review_mut(id)
            && !d.missing.contains(&note)
            && d.missing.len() < NOTES
        {
            d.missing.push(note);
        }
    }

    /// Why the Sorting Hat doesn't get a lookup: it is outside of its review, was made already, or
    /// the search has used up what it may ask for. Says so in the review as well.
    pub(super) fn lookup_refused(
        &mut self,
        t: &Task,
        c: &Connection,
        a: &Action,
        row: &Proposal,
        by_event: bool,
    ) -> Option<String> {
        if t.stream != 0 {
            return None;
        }
        let (since, at) = if let Some(id) = t.review {
            let Some(d) = self.discovery(id).filter(|d| d.open()) else {
                return Some("This review is closed.".into());
            };
            if !d.looks_at(c.id) {
                let name = self.bridge_name(c.id);
                return Some(format!("The person left {name} out of this search."));
            }
            let event = splunk::event(&self.events, a.event);
            if by_event && !event.is_some_and(|e| d.covers(e)) {
                return Some(format!(
                    "Event #{} isn't among those that this search looks at.",
                    a.event
                ));
            }
            if d.explored.contains(&self.lookup_key(row)) {
                let use_it = match a.kind.as_str() {
                    "search" | "thread" => {
                        "What it brought is stored: use events_search and events_get."
                    }
                    _ => "Work with its answer.",
                };
                return Some(format!(
                    "You have looked this up already for this request. {use_it}"
                ));
            }
            d.began
        } else {
            let mut said = self.messages.iter().rev();
            let last = said.find(|m| m.stream == 0 && m.author == "You");
            last.map_or((0, now()), |m| (m.id, m.at))
        };
        let its = |p: &&Proposal| {
            p.stream == 0
                && matches!(p.change, Change::Read(_))
                && self.same_agent(p.requester, Some(t.id))
        };
        let decided = self.proposals.iter().filter(|p| p.decided > Some(at));
        let at = decided
            .filter(its)
            .filter_map(|p| p.decided)
            .fold(at, Time::max);
        let its = self.proposals.iter().filter(|p| p.id > since).filter(its);
        let size = |p: &Proposal| {
            let message = self.messages.binary_search_by_key(&p.answer?, |m| m.id);
            Some(self.messages[message.ok()?].text.len())
        };
        let bytes: usize = its.clone().filter_map(size).sum();
        let limit = if its.count() >= LOOKUPS {
            format!("{LOOKUPS} lookups")
        } else if bytes >= BYTES {
            "reading a lot of data".into()
        } else if now() - at >= 60 * MINUTES {
            format!("{MINUTES} minutes")
        } else {
            return None;
        };
        if let Some(id) = t.review {
            self.note_missing(id, format!("It stopped asking services after {limit}."));
        }
        Some(format!(
            "This search has reached its limit, after {limit}. Work with what you have, and say what you could not look at."
        ))
    }
    /// Notes that a bridge can't be asked, as it is off or the person doesn't allow it.
    pub(super) fn lookup_withheld(&mut self, t: &Task, c: &Connection) {
        if let Some(id) = t.review {
            let name = self.bridge_name(c.id);
            self.note_missing(id, format!("A lookup in {name} wasn't possible."));
        }
    }
    /// Notes a lookup that was made for a review.
    pub(super) fn lookup_made(&mut self, t: &Task, idx: usize) {
        let key = self.lookup_key(&self.proposals[idx]);
        if let Some(d) = t.review.and_then(|id| self.review_mut(id).ok()) {
            d.explored.push(key);
        }
    }
    /// The events of an answer belong to the review that has asked for them.
    pub(super) fn lookup_brought(&mut self, pid: Id, events: &[Id], cut: bool) {
        let Some(p) = self.proposal(pid) else { return };
        let Some(id) = self.review_of(p) else { return };
        let (name, what) = (
            self.bridge_name(self.carrier(p).unwrap_or_default()),
            self.lookup_name(p),
        );
        if let Ok(d) = self.review_mut(id) {
            d.extra.extend(events);
            d.extra.sort_unstable();
            d.extra.dedup();
        }
        if cut {
            self.note_missing(id, format!("{name} returned only a part of {what}."));
        }
    }
    /// A lookup without an answer. It can be tried again, unless the person has declined it.
    pub(super) fn lookup_failed(&mut self, idx: usize, why: &str) {
        let p = &self.proposals[idx];
        let Some(id) = self.review_of(p) else { return };
        let (key, what) = (self.lookup_key(p), self.lookup_name(p));
        let name = self.bridge_name(self.carrier(p).unwrap_or_default());
        let why = cleaned(why.trim_end_matches('.'), 200);
        if let Ok(d) = self.review_mut(id) {
            d.explored.retain(|old| *old != key);
        }
        self.note_missing(id, format!("{name} couldn't show {what}: {why}."));
    }
    pub(super) fn lookup_declined(&mut self, idx: usize) {
        let p = &self.proposals[idx];
        let Some(id) = self.review_of(p) else { return };
        let what = self.lookup_name(p);
        let name = self.bridge_name(self.carrier(p).unwrap_or_default());
        self.note_missing(id, format!("You declined to look up {what} in {name}."));
    }
    /// The time that the person took for a decision isn't the search's, so its limit counts from
    /// there.
    pub(super) fn lookup_decided(&mut self, idx: usize) {
        self.proposals[idx].decided = Some(now());
    }
}

// ---- What the agent gets and does ----

impl State {
    /// A review as its agent gets it, or all of one draft.
    pub(super) fn review_data(&self, d: &Discovery, only: Option<Id>) -> Result<Value, String> {
        let mut data = json!({"revision": d.revision});
        let drafts: Vec<&Draft> = match only {
            Some(id) => {
                let draft = d.draft(id);
                vec![draft.ok_or_else(|| format!("Draft #{id} isn't in this review any more."))?]
            }
            None => d.drafts.iter().collect(),
        };
        let texts = drafts.iter().map(|d| d.summary.len().min(600) + 400);
        let texts: usize = match only {
            Some(_) => 12 * 1024,
            None => texts.sum(),
        };
        let room = ROOM.saturating_sub(texts + 6 * 1024) / drafts.len().max(1);
        let rows = drafts.iter().map(|draft| {
            let mut row = self.draft_row(draft);
            let (rows, others) = self.evidence_rows(draft, room.max(600));
            row["events"] = json!(rows);
            if !others.is_empty() {
                row["other_events"] = json!(others);
            }
            row["state_because"] = json!(draft.why);
            if only.is_some() {
                row["summary"] = json!(draft.summary);
                row["briefing"] = json!(draft.briefing);
            } else {
                row["summary"] = json!(clip_text(&draft.summary, 600));
                row["has_briefing"] = json!(!draft.briefing.is_empty());
            }
            row
        });
        data["drafts"] = json!(rows.collect::<Vec<_>>());
        if only.is_some() {
            return Ok(data);
        }
        let rules = d.rules.iter().map(|r| {
            let mut row = json!({"rule": r.id, "name": r.name, "text": r.text});
            if let Some((id, _)) = r.guideline {
                row["guideline_id"] = json!(guideline_id(id));
            }
            row
        });
        data["guidelines_offered"] = json!(rules.collect::<Vec<_>>());
        data["declined"] = json!(d.declined);
        data["missing"] = json!(d.missing);
        let removed = removed(d);
        if !removed.is_empty() {
            let titles = removed.iter().take(20).map(|draft| &draft.title);
            data["removed"] = json!(titles.collect::<Vec<_>>());
        }
        Ok(data)
    }
    fn draft_row(&self, d: &Draft) -> Value {
        let to = match d.goal {
            Goal::New => json!("a new workstream"),
            Goal::Stream(id) => json!({"workstream": id}),
            Goal::Proposal(id, _) => {
                let key = self.proposal(id).and_then(Proposal::pending_stream_key);
                json!({"proposal_key": key})
            }
        };
        let included = d.evidence.iter().filter(|row| row.included).count();
        json!({"draft": d.id, "title": d.title, "goes_to": to, "selected": d.selected,
            "state": state_name(d.activity), "included": included, "listed": d.evidence.len()})
    }
    /// The events of a draft as far as there is room, those that count first, and the numbers of
    /// the others.
    fn evidence_rows(&self, d: &Draft, mut room: usize) -> (Vec<Value>, Vec<Id>) {
        let mut all: Vec<_> = d.evidence.iter().collect();
        all.sort_by_key(|row| (!row.included, !row.sure));
        let (mut rows, mut others) = (vec![], vec![]);
        for r in all {
            let e = splunk::event(&self.events, r.event);
            let mut row = json!({"event": r.event, "why": r.reason});
            if let Some(e) = e {
                row["at"] = json!(review::dated(e.data.at));
                row["what"] = json!(event::snippet(e));
            }
            for (key, on) in [("sure", r.sure), ("included", r.included), ("gone", r.gone)] {
                if on {
                    row[key] = json!(true);
                }
            }
            if !r.links.is_empty() {
                row["workstreams"] = json!(r.links);
            }
            let size = event::size(&row) + 1;
            if others.is_empty() && size <= room {
                room -= size;
                rows.push(row);
            } else {
                others.push(r.event);
            }
        }
        (rows, others)
    }

    /// All that a turn for a review is told besides its task.
    pub(super) fn review_input(&self, d: &Discovery) -> Value {
        let mut data = self.review_data(d, None).unwrap_or_default();
        let (purpose, stream) = match d.purpose {
            Purpose::Work => ("work", None),
            Purpose::Related(stream) => ("related", stream),
        };
        data["purpose"] = json!(purpose);
        if let Some(id) = stream {
            data["stream"] = json!(id);
        }
        if !d.request.is_empty() {
            data[if d.by_agent { "clue" } else { "request" }] = json!(d.request);
        }
        if d.from > 0 {
            data["from"] = json!(review::dated(d.from));
        }
        data["to"] = json!(review::dated(d.to));
        let bridges = self.connections.iter().filter(|c| d.looks_at(c.id));
        let bridges = bridges.map(|c| {
            let service = c.builtin().unwrap_or(c.source).name();
            let id = format!(
                "{}:event:NUMBER",
                claude::service(c.builtin().unwrap_or(c.source))
            );
            json!({"name": self.bridge_name(c.id), "service": service,
                "events_get": {"bridge": bridge(c.id), "id": id}})
        });
        data["bridges"] = json!(bridges.collect::<Vec<_>>());
        let talk = &d.talk[d.talk.len().saturating_sub(12)..];
        let talk = talk
            .iter()
            .map(|line| json!({"mine": line.mine, "text": clip_text(&line.text, 1500)}));
        data["talk"] = json!(talk.collect::<Vec<_>>());
        json!({"review": data})
    }

    /// Keeps what the tool of a review has found, and returns it as short rows.
    pub(super) fn review_found(&mut self, id: Id, look: Look) -> Result<Value, String> {
        let d = self.review_mut(id)?;
        d.explored.extend(look.explored);
        d.candidates.extend(look.candidates);
        let extra = d.candidates.len().saturating_sub(CANDIDATES);
        d.candidates.drain(..extra);
        let mut data = look.data;
        if !look.missing.is_empty() {
            data["missing"] = json!(look.missing);
        }
        Ok(data)
    }

    /// Why an event is where it is now, or what a search has said about it.
    fn event_reason(&self, d: &Discovery, id: Id) -> Option<Reason> {
        let drafts = d.drafts.iter().flat_map(|d| &d.evidence);
        let drafts = drafts.filter(|row| row.event == id).map(|row| Reason {
            event: id,
            why: row.reason.clone(),
            sure: row.sure,
        });
        let found = d.candidates.iter().flat_map(|c| &c.events);
        let found = found.filter(|r| r.event == id);
        let drafted = drafts.max_by_key(|r| r.sure);
        drafted.or_else(|| found.max_by_key(|r| r.sure).cloned())
    }

    /// The rows for the events of an operation. Those that can't be used are left out with a note.
    fn reasons(
        &self,
        d: &Discovery,
        pick: Pick,
        to: Option<Id>,
        goal: Goal,
        notes: &mut Vec<String>,
    ) -> Result<Vec<Reason>, String> {
        let mut rows = vec![];
        if let Some(id) = pick.candidate {
            let c = d.candidates.iter().find(|c| c.id == id);
            let c = c.ok_or_else(|| {
                format!("There is no candidate {id}. Name its events, or use find_related.")
            })?;
            // What another draft has for sure, or the person has put there, stays there. Only an
            // event that is named moves.
            let elsewhere = |r: &&Reason| {
                let others = d.drafts.iter().filter(|other| Some(other.id) != to);
                let mut rows = others.flat_map(|d| &d.evidence);
                rows.any(|row| row.event == r.event && (row.sure || row.included))
            };
            let (taken, free): (Vec<_>, Vec<_>) = c.events.iter().partition(elsewhere);
            rows.extend(free.into_iter().cloned());
            if !taken.is_empty() {
                notes.push(format!(
                    "Left where it is, in another draft: {}. Name an event to move it.",
                    plural(taken.len(), "event")
                ));
            }
        }
        for id in pick.events {
            let known = self.event_reason(d, id);
            let sure = known.as_ref().is_some_and(|r| r.sure);
            let row = Reason {
                event: id,
                why: pick
                    .why
                    .clone()
                    .or(known.map(|r| r.why))
                    .unwrap_or_default(),
                sure: pick.sure.unwrap_or(sure),
            };
            rows.retain(|old: &Reason| old.event != id);
            rows.push(row);
        }
        let mut there = 0;
        rows.retain(|r| match self.unusable(d, r.event) {
            Some(why) => {
                notes.push(why);
                false
            }
            None => {
                let e = splunk::event(&self.events, r.event);
                let linked = |id: Id| e.is_some_and(|e| e.links.contains(&id));
                let known = matches!(goal, Goal::Stream(id) if linked(id));
                there += usize::from(known);
                !known
            }
        });
        if there > 0 {
            notes.push(format!(
                "Left out, as its workstream has it already: {}.",
                plural(there, "event")
            ));
        }
        let had = |r: &Reason| {
            let rows = d.drafts.iter().flat_map(|d| &d.evidence);
            rows.into_iter().any(|row| row.event == r.event)
        };
        let silent = rows.iter().filter(|r| r.why.is_empty() && !had(r));
        let silent: Vec<_> = silent.map(|r| format!("#{}", r.event)).take(20).collect();
        if !silent.is_empty() {
            return Err(format!(
                "Say why these belong there: {}.",
                silent.join(", ")
            ));
        }
        Ok(rows)
    }
    /// Why an event can't be put into a draft.
    fn unusable(&self, d: &Discovery, id: Id) -> Option<String> {
        let Some(e) = splunk::event(&self.events, id) else {
            return Some(format!("#{id} isn't a stored event."));
        };
        let mut rows = d.drafts.iter().flat_map(|d| &d.evidence);
        if event::gone(e) {
            Some(format!("#{id} was deleted."))
        } else if !d.covers(e) && !rows.any(|row| row.event == id) {
            Some(format!(
                "#{id} isn't among the events that this search looks at."
            ))
        } else {
            None
        }
    }
    fn goal(
        &self,
        d: &Discovery,
        workstream: Option<u32>,
        key: Option<&str>,
    ) -> Result<Goal, String> {
        match (workstream, key) {
            (Some(id), _) => {
                let id = Id::from(id);
                let known = id != 0 && self.active(id);
                known
                    .then_some(Goal::Stream(id))
                    .ok_or_else(|| format!("There is no active workstream {id}."))
            }
            (_, Some(key)) => {
                let mut open = self.proposals.iter();
                let open = open.find(|p| p.pending_stream_key().as_deref() == Some(key));
                if let Some(p) = open {
                    return Ok(Goal::Proposal(p.id, p.revision));
                }
                let id = key.split('_').nth(1).and_then(|id| id.parse().ok());
                let now = id.and_then(|id| self.proposal(id)?.pending_stream_key());
                Err(match now {
                    Some(now) => format!("That suggestion has changed. Its key is now {now}."),
                    None => "There is no open suggestion with this key any more.".into(),
                })
            }
            _ => Ok(match d.purpose {
                Purpose::Related(Some(id)) => Goal::Stream(id),
                _ => Goal::New,
            }),
        }
    }

    /// Changes the drafts as the Sorting Hat asks for it, as one edit. One that it made for an
    /// older revision is refused with the drafts as they are now.
    pub(super) fn review_tool(&mut self, id: Id, a: ReviewEdit) -> Result<Value, String> {
        let d = self.review_mut(id)?.clone();
        if d.revision != a.revision {
            let now = self.review_data(&d, None)?;
            return Ok(json!({"refused": CHANGED, "review": now}));
        }
        let (mut changes, mut notes) = (vec![], vec![]);
        for (n, op) in a.operations.into_iter().enumerate() {
            let done = self.review_operation(&d, op, &mut changes, &mut notes);
            done.map_err(|why| format!("operations[{n}]: {why}"))?;
        }
        notes.sort_unstable();
        notes.dedup();
        let more = notes.len().saturating_sub(20);
        notes.truncate(20);
        if more > 0 {
            notes.push(format!("{more} more like these."));
        }
        if changes.is_empty() {
            return Err(format!("Nothing is left to do. {}", notes.join(" ")));
        }
        self.edit_review(id, a.revision, changes, By::Hat)?;
        let d = self.discovery(id).ok_or("This review is gone.")?;
        let drafts = d.drafts.iter().map(|draft| {
            let mut row = self.draft_row(draft);
            if draft.revision == d.revision && d.revision != a.revision {
                row["changed"] = json!(true);
            }
            row
        });
        let mut answer = json!({"revision": d.revision, "drafts": drafts.collect::<Vec<_>>()});
        if d.revision == a.revision {
            answer["note"] = json!("The drafts were like this already.");
        }
        let rules = d.rules.iter();
        let rules = rules.map(|r| json!({"rule": r.id, "name": r.name, "text": r.text}));
        let rules: Vec<_> = rules.collect();
        if !rules.is_empty() {
            answer["guidelines_offered"] = json!(rules);
        }
        if !notes.is_empty() {
            answer["left_out"] = json!(notes);
        }
        Ok(answer)
    }

    fn review_operation(
        &self,
        d: &Discovery,
        op: ReviewOperation,
        changes: &mut Vec<discovery::Change>,
        notes: &mut Vec<String>,
    ) -> Result<(), String> {
        use discovery::Change as Edit;
        // An event that isn't in the draft any more is no reason to refuse the rest.
        let mut inside = |draft: Id, events: Vec<Id>| -> Vec<Id> {
            let Some(draft) = d.draft(draft) else {
                return events;
            };
            let (its, others) = events
                .into_iter()
                .partition(|id| draft.evidence.iter().any(|row| row.event == *id));
            let others: Vec<Id> = others;
            notes.extend(
                others
                    .iter()
                    .map(|id| format!("#{id} isn't in that draft.")),
            );
            its
        };
        match op {
            ReviewOperation::Create {
                title,
                candidate,
                events,
                why,
                sure,
                workstream,
                proposal_key,
                state,
                state_because,
                summary,
                briefing,
                selected,
            } => {
                let goal = self.goal(d, workstream, proposal_key.as_deref())?;
                let pick = Pick {
                    candidate,
                    events,
                    why,
                    sure,
                };
                let events = self.reasons(d, pick, None, goal, notes)?;
                if events.is_empty() && !matches!(goal, Goal::Proposal(..)) {
                    notes.push(format!("“{title}” would have no events."));
                    return Ok(());
                }
                let activity = state.map(activity).unwrap_or_default();
                let related = d.purpose != Purpose::Work;
                changes.push(Edit::Create {
                    draft: Box::new(Draft {
                        title: event::line(&title, 190),
                        goal,
                        selected: selected.unwrap_or(related || activity == Activity::Ongoing),
                        activity,
                        why: state_because.unwrap_or_default(),
                        summary: summary.unwrap_or_default(),
                        briefing: briefing.unwrap_or_default(),
                        ..Default::default()
                    }),
                    events,
                });
            }
            ReviewOperation::Rename { draft, title } => changes.push(Edit::Rename { draft, title }),
            ReviewOperation::Describe {
                draft,
                state,
                state_because,
                summary,
                briefing,
            } => changes.push(Edit::Describe {
                draft,
                activity: state.map(|s| (activity(s), state_because.unwrap_or_default())),
                summary,
                briefing,
            }),
            ReviewOperation::Aim {
                draft,
                workstream,
                proposal_key,
            } => {
                let goal = if workstream.is_none() && proposal_key.is_none() {
                    Goal::New
                } else {
                    self.goal(d, workstream, proposal_key.as_deref())?
                };
                changes.push(Edit::Aim { draft, goal });
            }
            ReviewOperation::Merge { into, from, title } => {
                changes.push(Edit::Merge { into, from, title });
            }
            ReviewOperation::Split { draft, parts } => {
                let source = d.draft(draft);
                let source = source
                    .ok_or_else(|| format!("Draft #{draft} isn't in this review any more."))?;
                // One that is named for two parts could belong to either.
                let mut times = std::collections::BTreeMap::<Id, usize>::new();
                for part in &parts {
                    for id in part.events.iter().collect::<BTreeSet<_>>() {
                        *times.entry(*id).or_default() += 1;
                    }
                }
                let mut done = vec![];
                for part in parts {
                    let events = inside(draft, part.events).into_iter().map(|id| {
                        let mut rows = source.evidence.iter();
                        let had = rows.find(|row| row.event == id);
                        Reason {
                            event: id,
                            why: part.why.clone().unwrap_or_default(),
                            sure: times.get(&id) == Some(&1)
                                && part.sure.unwrap_or(had.is_some_and(|row| row.sure)),
                        }
                    });
                    let events: Vec<_> = events.collect();
                    if !events.is_empty() {
                        done.push(discovery::Part {
                            title: part.title,
                            events,
                        });
                    }
                }
                if !done.is_empty() {
                    changes.push(Edit::Split { draft, parts: done });
                }
            }
            ReviewOperation::Add {
                draft,
                candidate,
                events,
                why,
                sure,
            } => {
                let goal = d.draft(draft).map_or(Goal::New, |d| d.goal);
                let pick = Pick {
                    candidate,
                    events,
                    why,
                    sure,
                };
                let events = self.reasons(d, pick, Some(draft), goal, notes)?;
                if !events.is_empty() {
                    changes.push(Edit::Add { draft, events });
                }
            }
            ReviewOperation::Drop { draft, events } => {
                let events = inside(draft, events);
                if !events.is_empty() {
                    changes.push(Edit::Drop { draft, events });
                }
            }
            ReviewOperation::Include { draft, events, on } => {
                let mut events = inside(draft, events);
                if on {
                    events.retain(|id| match self.unusable(d, *id) {
                        Some(why) => {
                            notes.push(why);
                            false
                        }
                        None => true,
                    });
                }
                let each = events.into_iter();
                changes.extend(each.map(|event| Edit::Include { draft, event, on }));
            }
            ReviewOperation::Select { draft, on } => changes.push(Edit::Select { draft, on }),
            ReviewOperation::Remove { draft } => changes.push(Edit::Remove { draft }),
            ReviewOperation::SuggestGuideline {
                rule,
                guideline_id: saved,
                name,
                text,
                their_words,
                example,
                conflict,
            } => {
                said(d, &their_words)?;
                let guideline = match saved {
                    None => None,
                    Some(saved) => {
                        let mut all = self.guidelines.iter();
                        let g = all.find(|g| guideline_id(g.id) == saved.as_str());
                        let g = g.ok_or("There is no guideline with this ID.")?;
                        Some((g.id, g.revision))
                    }
                };
                changes.push(Edit::Suggest {
                    rule: Box::new(Rule {
                        id: rule.unwrap_or(0),
                        name: name.unwrap_or_default(),
                        text: text.unwrap_or_default(),
                        example: example.unwrap_or_default(),
                        guideline,
                        conflict: conflict.unwrap_or_default(),
                        ..Default::default()
                    }),
                });
            }
            ReviewOperation::DropGuideline { rule } => changes.push(Edit::DropRule { rule }),
        }
        Ok(())
    }

    /// Starts a search for related events from a chat, whose card then has the result.
    pub(super) fn search_from_chat(&mut self, t: &Task, text: String) -> Result<Value, String> {
        // What it goes on with, and nothing that has come in since.
        let asked = self.asked_by(t).id;
        let mut said = self.messages.iter().rev();
        let last = said.find(|m| {
            m.id < asked && m.stream == t.stream && matches!(m.author.as_str(), "You" | "Wake")
        });
        if last.is_none_or(|m| m.author != "You") {
            return Err(
                "The person hasn't asked for this. Suggest the search to them instead.".into(),
            );
        }
        let stream = (t.stream != 0).then_some(t.stream);
        let its = self
            .reviews
            .iter()
            .filter(|d| d.open() && d.purpose == Purpose::Related(stream));
        if its.clone().any(|d| discovery::same_text(&d.request, &text)) {
            return Err("There is a card for this search in the chat already.".into());
        }
        if its.filter(|d| self.review_busy(d.id)).count() >= 2 {
            return Err(
                "Two searches from this chat are still running. Their results show up as cards here."
                    .into(),
            );
        }
        self.review_command(Command::FindRelated { stream, text })?;
        let d = self.reviews.last_mut().ok_or("This review is gone.")?;
        d.by_agent = true;
        Ok(json!({"review": d.id}))
    }

    /// Offers a new guideline, or another name, text or scope for a saved one, for the person to
    /// decide on. What an agent leaves out stays as it is.
    pub(super) fn propose_guideline(
        &mut self,
        chat: Id,
        a: ProposeGuideline,
    ) -> Result<Value, String> {
        let saved = match &a.guideline_id {
            Some(id) => {
                let mut all = self.guidelines.iter();
                let g = all.find(|g| guideline_id(g.id) == id.as_str());
                Some(g.ok_or("Unknown guideline")?.clone())
            }
            None => None,
        };
        let change = Change::Guideline(saved.as_ref().map_or(0, |g| g.id));
        // The Sorting Hat goes on from its card that waits, because the new one takes its place.
        let waiting = self.proposals.iter().rev().find(|p| {
            chat == 0
                && saved.is_some()
                && p.stream == 0
                && p.status == Status::Pending
                && p.change == change
        });
        let kept = match (waiting, &saved) {
            (Some(p), _) => (named(p).to_owned(), p.body.clone()),
            (None, Some(g)) => (g.display_name().into_owned(), g.text.clone()),
            (None, None) => Default::default(),
        };
        let name = a.name.map_or(kept.0, |name| name.trim().to_owned());
        let text = a.text.unwrap_or(kept.1);
        if name.chars().any(char::is_control) {
            return Err("Keep the name of the guideline on one line.".into());
        }
        let scope = match (&a.scope, &saved) {
            (Some(roles), _) => GuidelineScope::of(roles),
            (None, Some(g)) => g.scope,
            (None, None) => return Err("scope: a new guideline needs one".into()),
        };
        if chat == 0
            && let Some(why) = self.guideline_from_hat(scope, saved.as_ref(), &name, &text)?
        {
            return Ok(json!({"refused": why}));
        }
        if let Some(g) = &saved
            && (&*g.display_name(), &g.text, g.scope) == (&*name, &text, scope)
        {
            return Err("The guideline is saved like this already.".into());
        }
        let old = saved.as_ref().map(Guideline::display_name);
        let title = match old.filter(|old| *old != name) {
            Some(old) => format!("{old} → {name}"),
            None => name.clone(),
        };
        let id = self.propose(Proposal {
            stream: chat,
            change,
            target: title,
            base: saved.as_ref().map_or(0, |g| g.revision),
            original: saved.map(|g| g.text).unwrap_or_default(),
            body: text,
            note: a.reason,
            payload: json!({"scope": scope, "name": name}),
            ..Default::default()
        });
        Ok(json!({"proposal_id": claude::proposal_id(id)}))
    }

    /// Whether the Sorting Hat may offer this guideline in its chat. One that is refined takes the
    /// place of the card that waits, so that the person never has two for the same thing.
    ///
    /// If they have edited that card, their wording stays and is returned as the refusal. Only what
    /// the Sorting Hat offers after it was told can be a refinement of theirs.
    fn guideline_from_hat(
        &mut self,
        scope: GuidelineScope,
        saved: Option<&Guideline>,
        name: &str,
        text: &str,
    ) -> Result<Option<String>, String> {
        let shared = |g: &Guideline| {
            format!(
                "“{}” is not only for the Sorting Hat, so it can't be changed from here. The person can do that in Guidelines.",
                g.display_name()
            )
        };
        let own = GuidelineScope::sorting_hat();
        if let Some(g) = saved.filter(|g| g.scope != own) {
            return Err(shared(g));
        }
        if scope != own {
            return Err(
                "From here a guideline can only be for the Sorting Hat. Use the scope [\"sorting_hat\"]."
                    .into(),
            );
        }
        let target = saved.map_or(0, |g| g.id);
        let renamed = saved.is_some_and(|g| g.display_name() != name);
        let its = || self.guidelines.iter().filter(|g| g.scope.sorting_hat);
        let mut same = its().filter(|g| discovery::same_text(&g.text, text));
        if let Some(g) = same.find(|g| g.id != target || !renamed) {
            let mut said = format!(
                "The Sorting Hat goes by this already: “{}”.",
                g.display_name()
            );
            if target == 0 && g.scope == own {
                said += &format!(
                    " If the person wants another name for it, offer that with its guideline_id, {}.",
                    guideline_id(g.id)
                );
            }
            return Err(said);
        }
        let mut others = its().filter(|g| g.id != target && (target == 0 || renamed));
        if let Some(g) = others.find(|g| discovery::same_text(&g.display_name(), name)) {
            return Err(if target != 0 {
                format!(
                    "Another guideline is called “{}” already.",
                    g.display_name()
                )
            } else if g.scope == own {
                format!(
                    "“{}” is saved already. Offer a new version of it with its guideline_id, {}.",
                    g.display_name(),
                    guideline_id(g.id)
                )
            } else {
                shared(g)
            });
        }
        let change = Change::Guideline(target);
        let offered = |p: &Proposal| p.stream == 0 && matches!(p.change, Change::Guideline(_));
        // With the saved text, a card is about the name alone, and so is the answer to it.
        let keeps_text = saved.is_some_and(|g| discovery::same_text(&g.text, text));
        let same = self.proposals.iter().filter(|p| offered(p)).find(|p| {
            let again = discovery::same_text(&p.body, text);
            let called = p.change == change && named(p) == name;
            match p.status {
                Status::Pending => again && (called || p.change != change),
                Status::Rejected if discovery::same_text(&p.body, &p.original) => {
                    keeps_text && called
                }
                Status::Rejected => again && !keeps_text,
                _ => false,
            }
        });
        if let Some(p) = same {
            return Err(if p.status == Status::Pending {
                "The same guideline waits for the person already.".into()
            } else {
                "The person has declined this guideline. Don't offer it again. They can add it in Guidelines."
                    .into()
            });
        }
        let replaced = |p: &Proposal| {
            p.status == Status::Pending
                && p.stream == 0
                && p.change == change
                && (target != 0
                    || discovery::same_text(named(p), name)
                    || discovery::same_text(&p.body, text))
        };
        // What they have extended to other agents is no longer up to the Sorting Hat.
        let mut waiting = self.proposals.iter().filter(|p| replaced(p));
        if waiting.any(|p| self.proposed_scope(p) != own) {
            return Err("The person has made the guideline that waits apply to other agents, so it can't be changed from here. They can edit it on its card.".into());
        }
        let mut waiting = self.proposals.iter_mut().filter(|p| replaced(p));
        if let Some(p) = waiting.find(|p| p.revision > 1 && p.payload["told"] != p.revision) {
            p.payload["told"] = json!(p.revision);
            return Ok(Some(format!(
                "The person has edited the guideline that waits. It is now: “{}”. It stays like that, and nothing was offered. If they have asked for another change since, make it in their wording and offer that.",
                p.body
            )));
        }
        for p in self.proposals.iter_mut().filter(|p| replaced(p)) {
            stale(p, "A newer version takes its place.");
        }
        Ok(None)
    }
}
/// The name that an offered guideline would get.
fn named(p: &Proposal) -> &str {
    p.payload["name"].as_str().unwrap_or_default()
}
/// Which events an operation is about.
struct Pick {
    candidate: Option<Id>,
    events: Vec<Id>,
    why: Option<String>,
    sure: Option<bool>,
}
pub(super) fn guideline_id(id: Id) -> String {
    format!("gl_{id:026}")
}
/// The refusal for a tool that would change anything but the drafts.
pub(super) fn drafts_only(t: &Task) -> Result<(), String> {
    match t.review {
        Some(_) => Err(DRAFTS_ONLY.into()),
        None => Ok(()),
    }
}
/// Whether the person wrote these words here and meant them for good. A guideline never comes from
/// what a service says, however much that reads like a wish.
fn said(d: &Discovery, words: &str) -> Result<(), String> {
    let plain = |text: &str| {
        let lower = text.to_lowercase().replace('’', "'");
        let words = lower.split(|c: char| !c.is_alphanumeric() && c != '\'');
        let words = words
            .map(|word| word.trim_matches('\''))
            .filter(|w| !w.is_empty());
        format!(" {} ", words.collect::<Vec<_>>().join(" "))
    };
    let words = plain(words);
    let texts = d.talk.iter().rev().filter(|line| line.mine);
    let request = (!d.by_agent).then_some(&d.request);
    let mut texts = texts.map(|line| &line.text).chain(request);
    let text = texts.find(|text| plain(text).contains(&words));
    let text = text.filter(|_| words.split_whitespace().count() > 1);
    let text = text.ok_or("A guideline has to rest on the person's own words. Copy them from one of their messages in this review, or offer none.")?;
    const ONCE: [&str; 6] = [
        " just this time ",
        " only this time ",
        " just this once ",
        " only this once ",
        " this time only ",
        " only for this review ",
    ];
    if ONCE.iter().any(|once| plain(text).contains(once)) {
        return Err(
            "They meant this for now only. Change the drafts, and offer no guideline.".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
