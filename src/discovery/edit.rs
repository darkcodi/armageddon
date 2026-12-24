//! Changes to drafts. The person's controls and the tools of the Sorting Hat both end here. What
//! comes together is applied together or not at all, and undone together.
//!
//! Several drafts may list the same event while it is only possible there. One draft at most has
//! it for sure, and one at most includes it: whoever takes it into a draft leaves it out of the
//! others, and both drafts show as changed. So no confirmation puts an event in two places.
use super::*;
use crate::{
    domain::{self, BULK_EVENTS, Guideline, GuidelineScope, Proposal, State, Status},
    event, splunk,
};
use std::collections::{BTreeMap, BTreeSet};

/// In one edit.
const CHANGES: usize = 200;
const DRAFTS: usize = 60;
/// Of one draft, and of all of them together.
const EVIDENCE: usize = BULK_EVENTS;
const ROWS: usize = 4 * EVIDENCE;
const RULES: usize = 12;
/// How much can be undone. Every step holds the evidence of the drafts that it changed.
const STEPS: usize = 50;
const STEP_ROWS: usize = 2 * ROWS;
const DECLINED: usize = 100;
/// Remarks that are kept.
pub const TALK: usize = 100;

// In bytes, except for the name of a guideline.
pub const REQUEST: usize = 8192;
const TITLE: usize = 200;
const REASON: usize = 500;
const SUMMARY: usize = 2000;
const BRIEFING: usize = 8192;
const RULE: usize = 4000;
const NAME: usize = 100;

/// Who makes an edit. The Sorting Hat never agrees to anything in the person's place: it can't
/// check a guideline, allow a move or bring back a link that they removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Person,
    Hat,
}

/// Whether two guidelines say the same, apart from case and spacing.
pub fn same_text(a: &str, b: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        let text = text.trim().trim_end_matches('.').to_lowercase();
        text.split_whitespace().map(Into::into).collect()
    };
    words(a) == words(b)
}

fn optional(text: &str, what: &str, most: usize) -> Result<String, String> {
    let text = text.trim();
    if text.len() > most || text.contains('\0') {
        return Err(format!("Keep {what} within {most} bytes."));
    }
    Ok(text.into())
}
fn required(text: &str, what: &str, most: usize) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err(format!("Enter {what}."));
    }
    optional(text, what, most)
}
/// The name of a workstream, or of a draft that becomes one.
pub fn title(text: &str) -> Result<String, String> {
    let title = required(text, "a title", TITLE)?;
    if title.chars().any(char::is_control) {
        return Err("Keep the title on one line.".into());
    }
    Ok(title)
}
/// Two texts of drafts that become one.
fn joined(a: &str, b: &str, most: usize) -> String {
    let texts = [a, b].into_iter().filter(|text| !text.is_empty());
    let mut text = texts.collect::<Vec<_>>().join("\n\n");
    text.truncate(text.floor_char_boundary(most));
    text
}

fn find(s: &State, id: Id) -> Option<&Event> {
    splunk::event(&s.events, id)
}
fn deleted(e: &Event) -> bool {
    e.data.target["deleted"] == true
}
fn gone(e: &Event, s: &State) -> bool {
    deleted(e) || s.connection(e.connection).is_none()
}
fn active(id: Id, s: &State) -> bool {
    id != 0 && s.stream(id).is_some_and(|w| !w.archived)
}
/// Whether the person once took an event out of the workstream that a draft adds to.
fn removed(event: Id, goal: Goal, s: &State) -> bool {
    matches!(goal, Goal::Stream(id) if find(s, event).is_some_and(|e| e.removed_links.contains(&id)))
}
fn open(p: &Proposal) -> bool {
    p.change == domain::Change::Create && p.status == Status::Pending
}
/// Where a goal leads by now. A workstream or suggestion that is no more leaves a new workstream.
fn present(goal: Goal, s: &State) -> Goal {
    match goal {
        Goal::Stream(id) if !active(id, s) => Goal::New,
        Goal::Proposal(id, _) => match s.proposal(id) {
            Some(p) if open(p) && p.events.len() <= EVIDENCE => Goal::Proposal(id, p.revision),
            Some(p)
                if p.change == domain::Change::Create
                    && p.status == Status::Approved
                    && active(p.stream, s) =>
            {
                Goal::Stream(p.stream)
            }
            _ => Goal::New,
        },
        goal => goal,
    }
}
fn same_suggestion(a: Goal, b: Goal) -> bool {
    matches!((a, b), (Goal::Proposal(a, _), Goal::Proposal(b, _)) if a == b)
}
fn unchanged(row: &Evidence, s: &State) -> bool {
    find(s, row.event)
        .is_some_and(|e| (e.revision, &e.links, gone(e, s)) == (row.revision, &row.links, row.gone))
}
/// The saved guideline that a draft would change, if only the Sorting Hat goes by it.
fn own_guideline(id: Id, s: &State) -> Option<&Guideline> {
    let mut saved = s.guidelines.iter();
    saved.find(|g| g.id == id && g.scope == GuidelineScope::sorting_hat())
}

impl Draft {
    fn row(&self, event: Id) -> Option<&Evidence> {
        self.evidence.iter().find(|row| row.event == event)
    }
    fn row_mut(&mut self, event: Id) -> Result<&mut Evidence, String> {
        let row = self.evidence.iter_mut().find(|row| row.event == event);
        row.ok_or_else(|| format!("Event #{event} isn't in “{}”.", self.title))
    }
    /// Aims it elsewhere. What the person agreed to was meant for the old place.
    fn aim(&mut self, goal: Goal, s: &State) {
        if !same_suggestion(self.goal, goal) {
            self.offered.clear();
        }
        self.goal = goal;
        for row in &mut self.evidence {
            row.moves = false;
            row.included &= !removed(row.event, goal, s);
        }
    }
}

impl Discovery {
    /// Applies all of these changes as one edit, or none of them, and says why not. `next` is the
    /// last ID of the workspace.
    pub fn edit(
        &mut self,
        changes: Vec<Change>,
        by: By,
        s: &State,
        next: &mut Id,
    ) -> Result<(), String> {
        if changes.is_empty() || changes.len() > CHANGES {
            return Err(format!("Make between 1 and {CHANGES} changes at once."));
        }
        let mut merged = BTreeSet::new();
        let mut from = changes.iter().filter_map(|c| match c {
            Change::Merge { from, .. } => Some(from),
            _ => None,
        });
        if !from.all(|from| from.iter().all(|id| merged.insert(*id))) {
            return Err("A draft can only be merged once.".into());
        }
        let old = (
            self.drafts.clone(),
            self.rules.clone(),
            self.declined.clone(),
        );
        let mut ids = *next;
        let mut changes = changes.into_iter();
        let done = changes.try_for_each(|c| self.apply(c, by, s, &mut ids));
        // One that has given all its events to others has nothing left to say. It is only taken
        // away now, because the same edit may still name it.
        let empty = |d: &Draft| d.evidence.is_empty();
        let kept = |d: &Draft| old.0.iter().any(|o| o.id == d.id && empty(o));
        self.drafts.retain(|d| !empty(d) || kept(d));
        if let Err(why) = done.and_then(|()| self.check()) {
            (self.drafts, self.rules, self.declined) = old;
            return Err(why);
        }
        *next = ids;
        self.record(old.0, old.1, by);
        Ok(())
    }

    /// Takes back the last edit: titles, events, order, selections and guidelines.
    pub fn undo(&mut self) -> Result<(), String> {
        let last = self.undo.pop().ok_or("There is nothing to undo.")?;
        self.revision += 1;
        let drafts = std::mem::take(&mut self.drafts);
        for id in last.order {
            let before = last.drafts.iter().find(|d| d.id == id);
            let fresh = before.is_some();
            let draft = before.or_else(|| drafts.iter().find(|d| d.id == id));
            self.drafts.extend(draft.map(|d| Draft {
                fresh,
                revision: if fresh { self.revision } else { d.revision },
                ..d.clone()
            }));
        }
        let rules = std::mem::replace(&mut self.rules, last.rules);
        for r in &mut self.rules {
            let same = |now: &Rule| (now.id, now.revision) == (r.id, r.revision);
            r.fresh = !rules.iter().any(same);
            if r.fresh {
                r.revision = self.revision;
            }
        }
        // A guideline that is back isn't dismissed any more.
        let rules = &self.rules;
        self.declined
            .retain(|old| !rules.iter().any(|r| same_text(offers(r), old)));
        Ok(())
    }

    /// Whether the drafts still agree with the events, workstreams, suggestions and guidelines
    /// that they were made from.
    pub fn is_current(&self, s: &State) -> bool {
        self.drafts
            .iter()
            .all(|d| present(d.goal, s) == d.goal && d.evidence.iter().all(|row| unchanged(row, s)))
            && self.rules.iter().all(|r| {
                r.guideline.is_none_or(|(id, revision)| {
                    own_guideline(id, s).is_some_and(|g| g.revision == revision)
                })
            })
    }

    /// Brings the drafts up to date and marks what has changed. What the person agreed to for an
    /// event, a target or a guideline as it was before doesn't hold any more. This is no edit, so
    /// it can't be undone.
    pub fn refresh(&mut self, s: &State) {
        self.revision += 1;
        for at in 0..self.drafts.len() {
            let d = &mut self.drafts[at];
            let goal = present(d.goal, s);
            let mut changed = goal != d.goal;
            if changed {
                if same_suggestion(goal, d.goal) {
                    d.goal = goal;
                } else {
                    d.aim(goal, s);
                }
                // A new workstream isn't what they had agreed to.
                d.selected &= goal != Goal::New;
            }
            d.evidence.retain_mut(|row| {
                if unchanged(row, s) {
                    return true;
                }
                changed = true;
                let Some(e) = find(s, row.event) else {
                    return false;
                };
                let gone = gone(e, s);
                row.included &= !(gone && !row.gone || removed(e.id, goal, s));
                row.moves &= row.links == e.links;
                row.gone = gone;
                row.revision = e.revision;
                row.links.clone_from(&e.links);
                true
            });
            if changed {
                d.fresh = true;
                d.revision = self.revision;
                self.adopt(at, s);
            }
        }
        for r in &mut self.rules {
            let Some((id, revision)) = r.guideline else {
                continue;
            };
            let saved = own_guideline(id, s);
            if saved.is_some_and(|g| g.revision == revision) {
                continue;
            }
            r.guideline = saved.map(|g| (g.id, g.revision));
            // Another name alone doesn't bring the old text back.
            if let Some(g) = saved.filter(|_| same_text(&r.before, &r.text)) {
                r.text.clone_from(&g.text);
            }
            r.before = saved.map(|g| g.text.clone()).unwrap_or_default();
            if let Some(g) = s.guidelines.iter().find(|g| g.id == id)
                && saved.is_none()
            {
                r.conflict = shared(g);
            }
            r.selected = false;
            r.fresh = true;
            r.revision = self.revision;
        }
    }

    fn at(&self, draft: Id) -> Result<usize, String> {
        let at = self.drafts.iter().position(|d| d.id == draft);
        at.ok_or_else(|| format!("Draft #{draft} isn't in this review any more."))
    }
    fn get(&mut self, draft: Id) -> Result<&mut Draft, String> {
        let at = self.at(draft)?;
        Ok(&mut self.drafts[at])
    }
    fn rule(&mut self, rule: Id) -> Result<usize, String> {
        let at = self.rules.iter().position(|r| r.id == rule);
        at.ok_or_else(|| format!("Suggested guideline #{rule} isn't in this review any more."))
    }

    fn apply(&mut self, c: Change, by: By, s: &State, next: &mut Id) -> Result<(), String> {
        match c {
            Change::Select { draft, on } => self.get(draft)?.selected = on,
            Change::Rename { draft, title: text } => self.get(draft)?.title = title(&text)?,
            Change::Remove { draft } => {
                let at = self.at(draft)?;
                self.drafts.remove(at);
            }
            Change::Include { draft, event, on } => self.include(draft, event, on, by, s)?,
            Change::AllowMove { draft, event, on } => {
                let d = self.get(draft)?;
                let goal = d.goal;
                let row = d.row_mut(event)?;
                if on && by != By::Person {
                    return Err("Only the person can move an event out of a workstream.".into());
                }
                if on && !row.links.iter().any(|id| goal != Goal::Stream(*id)) {
                    return Err(format!("Event #{event} is in no other workstream."));
                }
                row.moves = on;
            }
            Change::Aim { draft, goal } => self.aim(draft, goal, s)?,
            Change::Add { draft, events } => self.add(draft, events, by, s)?,
            Change::Drop { draft, events } => {
                let d = self.get(draft)?;
                // The suggestion still has its own ones. Without a row nobody would see that they
                // aren't linked.
                let suggested = match d.goal {
                    Goal::Proposal(id, _) => s.proposal(id).map(|p| &p.events),
                    _ => None,
                };
                for event in events {
                    let row = d.row_mut(event)?;
                    row.included = false;
                    if !suggested.is_some_and(|ids| ids.contains(&event)) {
                        d.evidence.retain(|row| row.event != event);
                    }
                }
            }
            Change::Create { draft, events } => {
                *next += 1;
                let id = *next;
                self.drafts.push(Draft {
                    id,
                    title: title(&draft.title)?,
                    selected: draft.selected,
                    ..Default::default()
                });
                let activity = Some((draft.activity, draft.why));
                self.describe(id, activity, Some(draft.summary), Some(draft.briefing))?;
                self.aim(id, draft.goal, s)?;
                if !events.is_empty() || self.get(id)?.evidence.is_empty() {
                    self.add(id, events, by, s)?;
                }
            }
            Change::Describe {
                draft,
                activity,
                summary,
                briefing,
            } => self.describe(draft, activity, summary, briefing)?,
            Change::Merge { into, from, title } => self.merge(into, &from, title, s)?,
            Change::Split { draft, parts } => self.split(draft, parts, s, next)?,
            Change::SelectRule { rule, on } => {
                let at = self.rule(rule)?;
                if on && by != By::Person {
                    return Err("Only the person can choose to save a guideline.".into());
                }
                self.rules[at].selected = on;
            }
            Change::Suggest { rule } => self.suggest(*rule, by, s, next)?,
            Change::DropRule { rule } => {
                let at = self.rule(rule)?;
                let rule = self.rules.remove(at);
                if by == By::Person {
                    self.declined.push(offers(&rule).to_owned());
                    let extra = self.declined.len().saturating_sub(DECLINED);
                    self.declined.drain(..extra);
                }
            }
        }
        Ok(())
    }

    fn describe(
        &mut self,
        draft: Id,
        activity: Option<(Activity, String)>,
        summary: Option<String>,
        briefing: Option<String>,
    ) -> Result<(), String> {
        let d = self.get(draft)?;
        if let Some((activity, why)) = activity {
            d.why = optional(&why, "the reason for the state", REASON)?;
            d.activity = activity;
        }
        if let Some(text) = summary {
            d.summary = optional(&text, "the summary", SUMMARY)?;
        }
        if let Some(text) = briefing {
            d.briefing = optional(&text, "the briefing", BRIEFING)?;
        }
        Ok(())
    }

    fn include(&mut self, draft: Id, event: Id, on: bool, by: By, s: &State) -> Result<(), String> {
        let d = self.get(draft)?;
        let goal = d.goal;
        let row = d.row_mut(event)?;
        if on && find(s, event).is_none_or(deleted) {
            return Err(format!("Event #{event} was deleted."));
        }
        if on && !row.included && by != By::Person && removed(event, goal, s) {
            return Err(format!(
                "The person took event #{event} out of that workstream. Only they can add it again."
            ));
        }
        row.included = on;
        if on {
            let others = self.drafts.iter_mut().filter(|d| d.id != draft);
            for row in others.flat_map(|d| &mut d.evidence) {
                row.included &= row.event != event;
            }
        }
        Ok(())
    }

    fn aim(&mut self, draft: Id, goal: Goal, s: &State) -> Result<(), String> {
        let at = self.at(draft)?;
        match goal {
            Goal::New => {}
            Goal::Stream(id) if active(id, s) => {}
            Goal::Stream(_) => return Err("Choose an active workstream.".into()),
            Goal::Proposal(id, revision) => {
                let p = s.proposal(id);
                let p = p.filter(|p| open(p) && p.revision == revision);
                let p = p.ok_or("That suggestion has changed. Check its latest version.")?;
                if p.events.len() > EVIDENCE {
                    return Err(format!(
                        "“{}” has too many events to change here. Decide on it in Proposals.",
                        p.body
                    ));
                }
                let taken = |d: &&Draft| {
                    d.id != draft && matches!(d.goal, Goal::Proposal(other, _) if other == id)
                };
                if let Some(d) = self.drafts.iter().find(taken) {
                    return Err(format!(
                        "“{}” already goes on from that suggestion.",
                        d.title
                    ));
                }
            }
        }
        if self.drafts[at].goal != goal {
            self.drafts[at].aim(goal, s);
            self.adopt(at, s);
        }
        Ok(())
    }

    /// A draft that goes on from a suggestion shows all of its events, whatever their time. Only
    /// what the person sees is linked in the end. Later on, only what is new there joins it.
    fn adopt(&mut self, at: usize, s: &State) {
        let Goal::Proposal(id, _) = self.drafts[at].goal else {
            return;
        };
        let events = s.proposal(id).map_or(&[][..], |p| &p.events);
        let elsewhere = self.included(Some(self.drafts[at].id));
        let d = &mut self.drafts[at];
        let offered: BTreeSet<_> = d.offered.iter().copied().collect();
        let new = events.iter().filter(|id| !offered.contains(id));
        let new = new.filter_map(|id| find(s, *id)).filter(|e| !deleted(e));
        let new: Vec<_> = new.collect();
        d.offered.extend(new.iter().map(|e| e.id));
        let known: BTreeSet<_> = d.evidence.iter().map(|row| row.event).collect();
        let new = new.into_iter().filter(|e| !known.contains(&e.id));
        d.evidence.extend(new.map(|e| Evidence {
            event: e.id,
            revision: e.revision,
            reason: "Part of the open suggestion.".into(),
            sure: true,
            included: !elsewhere.contains(&e.id),
            links: e.links.clone(),
            moves: false,
            gone: gone(e, s),
        }));
    }
    fn included(&self, except: Option<Id>) -> BTreeSet<Id> {
        let drafts = self.drafts.iter().filter(|d| Some(d.id) != except);
        let rows = drafts.flat_map(|d| &d.evidence).filter(|row| row.included);
        rows.map(|row| row.event).collect()
    }

    /// The row for an event in a new place. `had` is the one from its old place, and what the
    /// person has chosen there holds.
    fn row(
        &self,
        r: &Reason,
        had: Option<&Evidence>,
        goal: Goal,
        by: By,
        s: &State,
    ) -> Result<Evidence, String> {
        let e = find(s, r.event).ok_or_else(|| format!("Event #{} isn't available.", r.event))?;
        if had.is_none() {
            if !self.covers(e) {
                return Err(format!(
                    "Event #{} isn't among those that this search looks at.",
                    e.id
                ));
            }
            if deleted(e) {
                return Err(format!("Event #{} was deleted.", e.id));
            }
        }
        let mut reason = optional(&event::line(&r.why, REASON + 1), "each reason", REASON)?;
        if reason.is_empty() {
            reason = match (had, by) {
                (Some(had), _) => had.reason.clone(),
                (None, By::Person) => "Added by you.".into(),
                (None, By::Hat) => return Err(format!("Say why event #{} belongs there.", e.id)),
            };
        }
        let included = match had {
            // They left out one that was sure, or took in one that wasn't.
            Some(had) if r.sure => had.included || !had.sure,
            Some(had) => had.included && !had.sure,
            None => r.sure,
        };
        Ok(Evidence {
            event: e.id,
            revision: e.revision,
            reason,
            sure: r.sure,
            included: included && !deleted(e) && !removed(e.id, goal, s),
            links: e.links.clone(),
            moves: false,
            gone: gone(e, s),
        })
    }

    /// Puts events into a draft. What is sure there, or the person has put there, leaves all
    /// other drafts. What is only possible stays in them as well.
    fn add(&mut self, draft: Id, events: Vec<Reason>, by: By, s: &State) -> Result<(), String> {
        let goal = self.get(draft)?.goal;
        if events.is_empty() {
            return Err("Name at least one event.".into());
        }
        for r in events {
            let here = self.at(draft)?;
            let own = self.drafts[here].row(r.event);
            if own.is_some_and(|own| own.sure || !r.sure) && by != By::Person {
                continue; // Nothing that is any stronger.
            }
            let others = || {
                let rows = self.drafts.iter().filter_map(|d| d.row(r.event));
                rows.max_by_key(|row| (row.included, row.sure))
            };
            let had = own.or_else(others);
            let sure = r.sure || by == By::Person && had.is_some_and(|had| had.sure);
            let mut row = self.row(&Reason { sure, ..r }, had, goal, by, s)?;
            row.included = match by {
                By::Person => !find(s, row.event).is_none_or(deleted),
                By::Hat => row.included && row.sure,
            };
            let moves = row.sure || row.included;
            for (at, d) in self.drafts.iter_mut().enumerate() {
                if at == here || moves {
                    d.evidence.retain(|old| old.event != row.event);
                }
            }
            self.drafts[here].evidence.push(row);
        }
        Ok(())
    }

    fn merge(
        &mut self,
        into: Id,
        from: &[Id],
        name: Option<String>,
        s: &State,
    ) -> Result<(), String> {
        let name = name.map(|name| title(&name)).transpose()?;
        self.at(into)?;
        if from.is_empty() || from.contains(&into) {
            return Err("Choose at least two drafts to merge.".into());
        }
        for &id in from {
            let at = self.at(id)?;
            let mut other = self.drafts.remove(at);
            let d = self.get(into)?;
            // The project exists already if one of them says so.
            let goal = if d.goal == Goal::New {
                other.goal
            } else {
                d.goal
            };
            for draft in [&mut *d, &mut other] {
                if draft.goal != goal {
                    draft.aim(goal, s);
                }
            }
            d.offered.append(&mut other.offered);
            let places = d.evidence.iter().enumerate();
            let places: BTreeMap<_, _> = places.map(|(at, row)| (row.event, at)).collect();
            for row in other.evidence {
                let Some(&at) = places.get(&row.event) else {
                    d.evidence.push(row);
                    continue;
                };
                let have = &mut d.evidence[at];
                have.included |= row.included;
                have.moves |= row.moves;
                if row.sure && !have.sure {
                    have.sure = true;
                    have.reason = row.reason;
                }
            }
            d.selected |= other.selected;
            if other.activity < d.activity {
                d.activity = other.activity;
                d.why = other.why;
            }
            d.summary = joined(&d.summary, &other.summary, SUMMARY);
            d.briefing = joined(&d.briefing, &other.briefing, BRIEFING);
        }
        if let Some(name) = name {
            self.get(into)?.title = name;
        }
        Ok(())
    }

    fn split(
        &mut self,
        draft: Id,
        parts: Vec<Part>,
        s: &State,
        next: &mut Id,
    ) -> Result<(), String> {
        let at = self.at(draft)?;
        let source = self.drafts[at].clone();
        if parts.is_empty() || parts.iter().any(|part| part.events.is_empty()) {
            return Err("Name the events of each new draft.".into());
        }
        let mut times = BTreeMap::new();
        for part in &parts {
            let ids: BTreeSet<_> = part.events.iter().map(|r| r.event).collect();
            if ids.len() < part.events.len() {
                return Err("Name each event once in a part.".into());
            }
            for id in ids {
                *times.entry(id).or_insert(0) += 1;
            }
        }
        let several = |id: Id| times.get(&id).is_some_and(|n| *n > 1);
        for (n, part) in parts.into_iter().enumerate() {
            let mut evidence = vec![];
            for r in part.events {
                let had = source.row(r.event);
                let had =
                    had.ok_or_else(|| format!("Event #{} isn't in “{}”.", r.event, source.title))?;
                if r.sure && several(r.event) {
                    return Err(format!(
                        "Event #{} can't surely belong to two drafts. Put it in one, or make it only possible in both.",
                        r.event
                    ));
                }
                let mut row = self.row(&r, Some(had), Goal::New, By::Hat, s)?;
                row.included &= !several(r.event);
                for d in &mut self.drafts {
                    if row.sure || row.included || d.id == draft {
                        d.evidence.retain(|old| old.event != row.event);
                    }
                }
                evidence.push(row);
            }
            *next += 1;
            let part = Draft {
                id: *next,
                title: title(&part.title)?,
                selected: source.selected,
                activity: source.activity,
                why: source.why.clone(),
                evidence,
                ..Default::default()
            };
            self.drafts.insert(at + 1 + n, part);
        }
        Ok(())
    }

    /// Offers a guideline, or changes one that was offered. One that says the same or has the same
    /// name is used again, saved or not, so that no two of them ever compete.
    fn suggest(&mut self, mut rule: Rule, by: By, s: &State, next: &mut Id) -> Result<(), String> {
        let mut at = match rule.id {
            0 => None,
            id => Some(self.rule(id)?),
        };
        // The saved one that it is for.
        let of = |r: &Rule| r.guideline.map(|(id, _)| id);
        let goal = of(&rule).or_else(|| at.and_then(|at| of(&self.rules[at])));
        let changes = |r: &Rule| goal.is_some() && of(r) == goal;
        let goal = s.guidelines.iter().find(|g| Some(g.id) == goal);
        if by == By::Hat {
            let offered = at.or_else(|| self.rules.iter().position(changes));
            keep_the_rest(&mut rule, offered.map(|at| &self.rules[at]), goal);
        }
        let name = required(&rule.name, "a name for the guideline", 4 * NAME)?;
        if name.chars().count() > NAME || name.chars().any(char::is_control) {
            return Err(format!(
                "Enter a guideline name up to {NAME} characters on one line."
            ));
        }
        let text = required(&rule.text, "the guideline", RULE)?;
        let example = optional(&rule.example, "the example", REASON)?;
        let mut conflict = optional(&rule.conflict, "the conflict", REASON)?;
        let renamed = goal.is_some_and(|g| g.display_name() != name);
        let keeps_text = goal.is_some_and(|g| same_text(&g.text, &text));
        let offer = if keeps_text { &name } else { &text };
        let mut saved = s.guidelines.iter().filter(|g| g.scope.sorting_hat);
        if by == By::Person {
            // Their own words settle it.
            conflict.clear();
        } else if self.declined.iter().any(|old| same_text(old, offer)) {
            return Err(
                "The person has dismissed this guideline here. Don't offer it again.".into(),
            );
        } else if renamed {
            let mut others = self.rules.iter().enumerate();
            let taken = others
                .any(|(i, r)| Some(i) != at && !changes(r) && same_text(&r.name, &name))
                || saved.clone().any(|g| {
                    goal.is_some_and(|goal| goal.id != g.id) && same_text(&g.display_name(), &name)
                });
            if taken {
                return Err(format!("Another guideline is called “{name}” already."));
            }
        }
        let known = |g: &Guideline| {
            same_text(&g.text, &text) && !(renamed && goal.is_some_and(|goal| goal.id == g.id))
        };
        if saved.clone().any(known) {
            // The Sorting Hat goes by it already.
            if let Some(at) = at {
                self.rules.remove(at);
            }
            return Ok(());
        }
        let mut others = self.rules.iter().filter(|r| !changes(r));
        if at.is_none() && others.any(|r| same_text(&r.text, &text)) {
            return Ok(());
        }
        let named = |r: &Rule| same_text(&r.name, &name);
        at = at.or_else(|| self.rules.iter().position(named));
        let mut target = rule
            .guideline
            .or_else(|| at.and_then(|at| self.rules[at].guideline));
        if target.is_none()
            && let Some(g) = saved.find(|g| same_text(&g.display_name(), &name))
        {
            if g.scope == GuidelineScope::sorting_hat() {
                target = Some((g.id, g.revision));
            } else if conflict.is_empty() {
                conflict = shared(g);
            }
        }
        let mut before = String::new();
        if let Some((id, revision)) = target {
            let g = s.guidelines.iter().find(|g| g.id == id);
            let g = g.ok_or("That guideline isn't there any more.")?;
            if g.scope != GuidelineScope::sorting_hat() {
                return Err(shared(g));
            }
            if g.revision != revision {
                return Err(format!(
                    "“{}” has changed. Check its latest version.",
                    g.display_name()
                ));
            }
            before.clone_from(&g.text);
            let other = |r: &Rule| r.guideline.is_some_and(|(other, _)| other == id);
            let other = self.rules.iter().position(other);
            if at.is_some() && other.is_some() && other != at {
                return Err(format!(
                    "Another suggestion already changes “{}”.",
                    g.display_name()
                ));
            }
            at = at.or(other);
        }
        let at = match at {
            Some(at) => at,
            None => {
                *next += 1;
                self.rules.push(Rule {
                    id: *next,
                    ..Default::default()
                });
                self.rules.len() - 1
            }
        };
        let old = &mut self.rules[at];
        if target.is_none() {
            before.clone_from(if old.text == text {
                &old.before
            } else {
                &old.text
            });
        }
        let new = Rule {
            id: old.id,
            revision: old.revision,
            name,
            text,
            example,
            guideline: target,
            before,
            conflict,
            selected: old.selected,
            fresh: old.fresh,
        };
        if *old != new {
            *old = Rule {
                selected: false,
                ..new
            };
        }
        Ok(())
    }

    fn check(&self) -> Result<(), String> {
        if self.drafts.len() > DRAFTS {
            return Err(format!(
                "A review has room for {DRAFTS} drafts. Merge or remove some first."
            ));
        }
        let rows = self.drafts.iter().map(|d| d.evidence.len());
        if rows.clone().any(|n| n > EVIDENCE) || rows.sum::<usize>() > ROWS {
            return Err(format!(
                "A draft has room for {EVIDENCE} events, and a review for {ROWS}."
            ));
        }
        if self.rules.len() > RULES {
            return Err(format!(
                "A review has room for {RULES} suggested guidelines."
            ));
        }
        Ok(())
    }

    /// Marks what an edit has changed and makes it one step to undo. An edit that changed nothing
    /// leaves no trace.
    fn record(&mut self, drafts: Vec<Draft>, rules: Vec<Rule>, by: By) {
        if self.drafts == drafts && self.rules == rules {
            return;
        }
        self.revision += 1;
        // The person sees their own check mark. Only the rest is worth pointing out.
        let quiet = by == By::Person;
        for d in &mut self.drafts {
            let Some(old) = drafts.iter().find(|old| old.id == d.id) else {
                (d.fresh, d.revision) = (true, self.revision);
                continue;
            };
            if d == old {
                d.fresh = false;
                continue;
            }
            let selected = std::mem::replace(&mut d.selected, old.selected);
            d.fresh = d != old || !quiet;
            d.selected = selected;
            d.revision = self.revision;
        }
        for r in &mut self.rules {
            let Some(old) = rules.iter().find(|old| old.id == r.id) else {
                (r.fresh, r.revision) = (true, self.revision);
                continue;
            };
            if r == old {
                r.fresh = false;
                continue;
            }
            let selected = std::mem::replace(&mut r.selected, old.selected);
            r.fresh = r != old || !quiet;
            r.selected = selected;
            r.revision = self.revision;
        }
        let order = drafts.iter().map(|d| d.id).collect();
        let kept = |old: &Draft| {
            let mut now = self.drafts.iter();
            now.any(|d| d.id == old.id && d.revision != self.revision)
        };
        let drafts = drafts.into_iter().filter(|old| !kept(old)).collect();
        self.undo.push(Edit {
            order,
            drafts,
            rules,
        });
        let size = |e: &Edit| e.drafts.iter().map(|d| d.evidence.len()).sum::<usize>();
        while self.undo.len() > STEPS
            || self.undo.len() > 1 && self.undo.iter().map(size).sum::<usize>() > STEP_ROWS
        {
            self.undo.remove(0);
        }
    }
}

/// What the person says no to when they dismiss a guideline: its text, or its name if it only gives
/// a saved one another name.
fn offers(r: &Rule) -> &str {
    if r.guideline.is_some() && same_text(&r.before, &r.text) {
        &r.name
    } else {
        &r.text
    }
}

/// What the Sorting Hat has left out stays as it is offered, or else as it is saved.
fn keep_the_rest(new: &mut Rule, offered: Option<&Rule>, saved: Option<&Guideline>) {
    let (name, text) = match (offered, saved) {
        (Some(r), _) => (r.name.clone(), r.text.clone()),
        (None, Some(g)) => (g.display_name().into_owned(), g.text.clone()),
        (None, None) => return,
    };
    if new.name.is_empty() {
        new.name = name;
    }
    if new.text.is_empty() {
        new.text = text;
        // These are about the text.
        if let Some(r) = offered {
            for (new, old) in [
                (&mut new.example, &r.example),
                (&mut new.conflict, &r.conflict),
            ] {
                if new.is_empty() {
                    new.clone_from(old);
                }
            }
        }
    }
}

fn shared(g: &Guideline) -> String {
    format!(
        "“{}” is not only for the Sorting Hat. It can be changed in Guidelines.",
        g.display_name()
    )
}
