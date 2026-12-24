//! How much a set of events is, and what happened in it.
use super::graph::{What, item, v1};
use crate::{
    domain::Event,
    event::{self, line},
};
use armageddon_proto::text::cleaned;
use std::{collections::BTreeSet, fmt};

/// How many items events are about. Its text is "2 MRs, 23 messages, 1 issue".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Merge requests, whatever happened to them.
    pub changes: usize,
    pub messages: usize,
    /// Issues in Jira and the like.
    pub tickets: usize,
    /// Different alerts, errors and watched searches, however often they came.
    pub alerts: usize,
    /// Events of any other kind, such as pipelines.
    pub others: usize,
}
impl fmt::Display for Counts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts = [
            (self.changes, "MR"),
            (self.messages, "message"),
            (self.tickets, "issue"),
            (self.alerts, "alert"),
            (self.others, "other event"),
        ];
        let some = parts.iter().filter(|(n, _)| *n > 0);
        let some = some.map(|(n, name)| format!("{n} {name}{}", if *n == 1 { "" } else { "s" }));
        let some: Vec<_> = some.collect();
        if some.is_empty() {
            return f.write_str("No events");
        }
        f.write_str(&some.join(", "))
    }
}

/// Counts events, each once. Deleted ones don't count.
pub fn counts<'a>(events: impl IntoIterator<Item = &'a Event>) -> Counts {
    let (mut counts, mut ids, mut items) = (Counts::default(), BTreeSet::new(), BTreeSet::new());
    for e in events {
        if event::gone(e) || !ids.insert(e.id) {
            continue;
        }
        let what = What::of(e);
        // The lines of one watched search are one alert.
        let name = match (what, v1(e)["subject"].as_str()) {
            (What::Log, Some(subject)) => subject.into(),
            _ => item(e),
        };
        let mut once = || usize::from(items.insert(name.clone()));
        match what {
            What::Change => counts.changes += once(),
            What::Ticket => counts.tickets += once(),
            What::Alert | What::Log => counts.alerts += once(),
            What::Thread => counts.messages += 1,
            What::Build | What::Other => counts.others += 1,
        }
    }
    counts
}

/// What happened, one line for each event under its day (UTC), such as
/// `#12 Slack, #payments, Alex Kim: Are we charging people twice?`. The texts are the providers'
/// own, each cut and on one line. When there are too many events for `bytes`, it keeps what began,
/// changed or ended something, and says how many are missing.
pub fn timeline<'a>(events: impl IntoIterator<Item = &'a Event>, bytes: usize) -> String {
    let mut events: Vec<&Event> = events.into_iter().filter(|e| !event::gone(e)).collect();
    events.sort_by_key(|e| (e.data.at, e.id));
    events.dedup_by_key(|e| e.id);
    let mut items = BTreeSet::new();
    let begins: Vec<bool> = events.iter().map(|e| items.insert(item(e))).collect();
    let weight = |i: usize| {
        let e = events[i];
        let kind = v1(e)["kind"].as_str().unwrap_or_default();
        let turns = matches!(
            kind,
            "change.opened"
                | "change.merged"
                | "change.closed"
                | "ticket.created"
                | "ticket.transitioned"
                | "alert.fired"
                | "alert.resolved"
                | "deploy.finished"
                | "deploy.failed"
        );
        match What::of(e) {
            _ if i + 1 == events.len() => 5,
            _ if turns => 4,
            What::Log | What::Build => 0,
            _ if begins[i] => 3,
            _ if v1(e)["actor"]["is_me"] == true => 2,
            _ => 1,
        }
    };
    let mut best: Vec<_> = (0..events.len()).map(|i| (weight(i), i)).collect();
    best.sort_unstable_by(|a, b| b.cmp(a));
    let mut text = String::new();
    // The longest lines fit 20 times into the usual size.
    for most in [80, 60, 40, 20, 10, 5, 2] {
        best.truncate(most);
        let keep: BTreeSet<usize> = best.iter().map(|(_, i)| *i).collect();
        text = lines(&events, &keep);
        if text.len() <= bytes {
            break;
        }
    }
    text
}

fn lines(events: &[&Event], keep: &BTreeSet<usize>) -> String {
    let (mut text, mut day, mut next) = (String::new(), String::new(), 0);
    for &i in keep {
        if i > next {
            text.push_str(&format!("… {} more\n", i - next));
        }
        next = i + 1;
        let at = chrono::DateTime::from_timestamp(events[i].data.at, 0);
        let this = at.map_or("Undated".into(), |t| t.format("%Y-%m-%d").to_string());
        if this != day {
            text.push_str(&format!("{this}\n"));
            day = this;
        }
        text.push_str(&format!("{}\n", entry(events[i])));
    }
    text
}

fn entry(e: &Event) -> String {
    let v = v1(e);
    let talk = match v["kind"].as_str().unwrap_or_default() {
        "change.commented" | "ticket.commented" | "ticket.mentioned" => true,
        kind => kind.starts_with("message.") || kind.starts_with("query."),
    };
    let item = v["subject_title"].as_str().unwrap_or_default();
    let place = event::place(e);
    let place = match What::of(e) {
        What::Change | What::Ticket | What::Alert if talk && !item.is_empty() => line(item, 80),
        _ => line(&place, 80),
    };
    let mut said = if talk {
        line(&e.data.body, 200)
    } else {
        let head = event::headline(e);
        let body = line(&e.data.body, 120);
        let gap = if body.is_empty() { "" } else { ": " };
        format!("{head}{gap}{body}")
    };
    if said.trim().is_empty() {
        said = event::headline(e);
    }
    let me = v["actor"]["is_me"] == true;
    let who = if me {
        Some("the user".into())
    } else {
        event::who(e)
    };
    let from = [Some(e.source.name().to_owned()), Some(place), who];
    let from = from.into_iter().flatten().filter(|s| !s.is_empty());
    let from = from.collect::<Vec<_>>().join(", ");
    format!("#{} {}: {}", e.id, cleaned(&from, 200), cleaned(&said, 260))
}
