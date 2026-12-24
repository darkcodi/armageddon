//! What the Sorting Hat finds and says about it in the demo. It groups the demo's events with the
//! same search as the app does, but the names and answers are written down here: no agent runs.
use crate::{
    backend::terminal,
    discovery::{
        Activity, By, Change, Discovery, Draft, Found, Goal, Part, Purpose, Reason, Rule, Stage,
    },
    domain::*,
    event,
    related::{self, Clue, Limits, counts},
    splunk,
};
use std::collections::{BTreeMap, BTreeSet};

/// How long each step shows, in seconds.
const STEP: Time = 1;

/// The projects in the demo's events, by a ticket or merge request: a name, what it is about and
/// what a Lead has to know.
const PROJECTS: [(&str, &str, &str, &str); 4] = [
    (
        "PAY-448",
        "Payment retries redesign",
        "Some customers were charged twice when a payment timed out. The first fix has landed, and no new cases came up. The second one, a key for each charge, waits for Sam's review.",
        "!301 checks for an earlier charge and is merged. !306 gives each charge its own key and is in review. Open question: charges that were started before the deploy.",
    ),
    (
        "AUTH-72",
        "OAuth migration",
        "Services move from passwords to OAuth before the audit in January. Four of nine are done, and !221 is open for the rest.",
        "!214 is merged, !221 is in review. Two services follow this week, three are left after that. Priya reports to the auditors.",
    ),
    (
        "acme/web!298",
        "Limits for the public API",
        "Jon asked for your review of !298. He answered your question about clients that are over the limit.",
        "Review of !298 by Jon Lee. He wants to add the 429 to the docs.",
    ),
    (
        "DOC-18",
        "Deployment guide",
        "The guide names the new servers. The change is merged and the issue is closed.",
        "Done with !88.",
    ),
];

/// Searches and turns that run, and since when.
#[derive(Default)]
pub(super) struct Searches(BTreeMap<Id, Time>);

impl Searches {
    /// Goes on with every open review that has something to do.
    pub fn advance(&mut self, s: &mut State, at: Time) {
        let open = s.reviews.iter().filter(|d| d.open());
        let ids: Vec<Id> = open.map(|d| d.id).collect();
        self.0.retain(|id, _| ids.contains(id));
        for id in ids {
            let Some(d) = s.discovery(id).cloned() else {
                continue;
            };
            let asked = d.talk.last().filter(|r| r.mine).map(|r| r.text.clone());
            let searching = d.stage == Stage::Searching;
            // Without a turn, the request was stopped.
            let works = asked.is_some() && s.review_turn(id).is_some();
            if !searching && (!works || d.stage != Stage::Ready) {
                self.0.remove(&id);
                continue;
            }
            let passed = at - *self.0.entry(id).or_insert(at);
            let done = if searching {
                search(s, &d, passed)
            } else {
                turn(s, id);
                passed >= 2 * STEP
            };
            if !done {
                continue;
            }
            self.0.remove(&id);
            let its = |t: &&mut Task| t.review == Some(id) && !terminal(&t.status);
            for t in s.tasks.iter_mut().filter(its) {
                t.status = "Completed".into();
            }
            // A message can come while it still searches.
            let (changes, text) = match asked {
                Some(text) if !searching => answer(s, &d, &text),
                _ => found(s, &d),
            };
            let text = match s.edit_review(id, d.revision, changes, By::Hat) {
                Err(why) if !text.is_empty() => why,
                _ => text,
            };
            if !text.is_empty() {
                let _ = s.review_remark(id, false, text);
            }
            if let Ok(d) = s.review_mut(id) {
                d.stage = Stage::Ready;
            }
        }
    }
}

/// The steps of a search. True after the last one.
fn search(s: &mut State, d: &Discovery, passed: Time) -> bool {
    let events: Vec<_> = s.events.iter().filter(|e| d.covers(e)).collect();
    let all = counts(events.iter().copied());
    let step = passed / STEP;
    let from = |at: Time, n: usize| if step >= at { n } else { 0 };
    let found = Found {
        events: events.len(),
        changes: from(1, all.changes),
        messages: from(2, all.messages),
        tickets: from(2, all.tickets),
        alerts: from(2, all.alerts),
        connecting: step >= 3,
    };
    if let Ok(d) = s.review_mut(d.id) {
        d.found = found;
    }
    step >= 4
}

/// The turn that a request has queued begins.
fn turn(s: &mut State, review: Id) {
    let its = |t: &&mut Task| t.review == Some(review) && t.status == "Queued";
    for t in s.tasks.iter_mut().filter(its) {
        t.status = "Running".into();
    }
}

/// The drafts for what a search has found, next to those that there are.
fn found(s: &State, d: &Discovery) -> (Vec<Change>, String) {
    let events = s.events.iter().filter(|e| d.covers(e));
    if let Purpose::Related(stream) = d.purpose {
        return match gather(s, d, &d.request, stream) {
            Some(draft) if d.drafts.is_empty() => (vec![draft], String::new()),
            _ => (vec![], String::new()),
        };
    }
    let work = related::groups(events, now(), &Limits::default());
    let known = |r: &Reason| {
        let mut rows = d.drafts.iter().flat_map(|d| &d.evidence);
        rows.any(|row| row.event == r.event)
    };
    let mut changes = vec![];
    for group in work.groups {
        if group.events.iter().any(known) {
            continue;
        }
        let named = |name: &str| group.refs.iter().any(|r| r.ends_with(name));
        let project = PROJECTS.iter().find(|(name, ..)| named(name));
        let (title, summary, briefing) = match project {
            Some((_, title, summary, briefing)) => (*title, *summary, *briefing),
            None => (group.title.as_str(), "", ""),
        };
        let stream = group.streams.first().map(|(id, _)| *id);
        let stream = stream.filter(|id| s.stream(*id).is_some_and(|w| !w.archived));
        changes.push(Change::Create {
            draft: Box::new(Draft {
                title: title.into(),
                goal: stream.map_or(Goal::New, Goal::Stream),
                selected: group.activity != Activity::Completed,
                activity: group.activity,
                why: group.why,
                summary: summary.into(),
                briefing: briefing.into(),
                ..Default::default()
            }),
            events: group.events,
        });
    }
    let done = |c: &&Change| matches!(c, Change::Create { draft, .. } if !draft.selected);
    let text = if changes.iter().any(|c| done(&c)) {
        "I left what is already done unchecked."
    } else {
        ""
    };
    (changes, text.into())
}

/// One draft with everything that belongs to a clue and that no other draft has.
fn gather(s: &State, d: &Discovery, text: &str, stream: Option<Id>) -> Option<Change> {
    let events = s.events.iter().filter(|e| d.covers(e));
    let limits = Limits {
        stream,
        ..Default::default()
    };
    let mut events = related::find(events, &Clue::read(text, now()), &limits).matches;
    let rows = d.drafts.iter().flat_map(|d| &d.evidence);
    let taken: BTreeSet<Id> = rows
        .filter(|row| row.included)
        .map(|row| row.event)
        .collect();
    events.retain(|r| !taken.contains(&r.event));
    let sure = events.iter().filter(|r| r.sure);
    let sure: Vec<_> = sure
        .filter_map(|r| splunk::event(&s.events, r.event))
        .collect();
    let main = sure
        .iter()
        .find(|e| e.source != Source::Slack)
        .or(sure.first())?;
    let names = |name: &str| {
        let has = |e: &&&Event| {
            let v = &e.data.target["v1"];
            let refs = v["refs"].as_array().into_iter().flatten();
            let mut refs = refs.chain([&v["subject"]]).filter_map(|r| r.as_str());
            refs.any(|r| r.ends_with(name))
        };
        sure.iter().filter(has).count()
    };
    let project = PROJECTS.iter().max_by_key(|(name, ..)| names(name));
    let project = project.filter(|(name, ..)| names(name) > 0);
    let title = project.map(|(_, title, ..)| (*title).to_owned());
    let title = title.unwrap_or_else(|| event::line(&event::headline(main), 80));
    Some(Change::Create {
        draft: Box::new(Draft {
            title,
            goal: stream.map_or(Goal::New, Goal::Stream),
            selected: true,
            activity: Activity::Ongoing,
            summary: project.map_or("", |(_, _, summary, _)| summary).into(),
            briefing: project.map_or("", |(_, _, _, briefing)| briefing).into(),
            ..Default::default()
        }),
        events,
    })
}

/// Does what a message asks for, if it is one of the few things that the demo knows.
fn answer(s: &State, d: &Discovery, text: &str) -> (Vec<Change>, String) {
    let words = text.to_lowercase();
    let says = |all: &[&str]| all.iter().any(|word| words.contains(word));
    let named = |d: &&Draft| {
        let title = d.title.to_lowercase();
        let mut title = title.split_whitespace().filter(|word| word.len() > 4);
        title.any(|word| words.contains(word))
    };
    let drafts: Vec<&Draft> = d.drafts.iter().filter(named).collect();
    if says(&["merge", "combine", "same project"])
        && let [into, from @ ..] = drafts.as_slice()
        && !from.is_empty()
    {
        let merge = Change::Merge {
            into: into.id,
            from: from.iter().map(|d| d.id).collect(),
            title: None,
        };
        return (
            vec![merge],
            format!("I combined them into **{}**.", into.title),
        );
    }
    if says(&["split"])
        && let [draft] = drafts.as_slice()
    {
        let talk = draft.evidence.iter().filter(|row| {
            splunk::event(&s.events, row.event).is_some_and(|e| e.source == Source::Slack)
        });
        let events: Vec<_> = talk
            .map(|row| Reason {
                event: row.event,
                why: String::new(),
                sure: row.sure,
            })
            .collect();
        if !events.is_empty() {
            let title = format!("{} discussions", draft.title);
            let reply = format!("I moved the conversations into **{title}**.");
            let draft = draft.id;
            let parts = vec![Part { title, events }];
            return (vec![Change::Split { draft, parts }], reply);
        }
    }
    if says(&["always", "never", "prefer", "from now on", "review !"]) {
        let mut changes = vec![];
        for draft in d.drafts.iter().filter(|d| d.title.contains("API")) {
            changes.push(Change::Rename {
                draft: draft.id,
                title: "Review !298 for Jon".into(),
            });
        }
        changes.push(Change::Suggest {
            rule: Box::new(Rule {
                name: "Merge request review naming".into(),
                text: "When I need to review someone else's merge request, name the workstream “Review !<number> for <author>”.".into(),
                example: "Review !298 for Jon".into(),
                ..Default::default()
            }),
        });
        let reply =
            "I renamed it. You can save this as a guideline, so that I do the same next time.";
        return (changes, reply.into());
    }
    match gather(s, d, text, None) {
        Some(draft) => (vec![draft], "I found this and added it to the list.".into()),
        None => (
            vec![],
            "I found nothing more about that in these events. A channel, a name or a ticket could help.".into(),
        ),
    }
}
