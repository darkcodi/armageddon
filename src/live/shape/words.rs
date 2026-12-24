//! What the review says about its drafts and events, in few words.
use super::*;

pub(in crate::live) fn number(n: usize, one: &str) -> String {
    format!("{} {one}{}", thousands(n), if n == 1 { "" } else { "s" })
}

pub(in crate::live) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(c);
    }
    text
}

pub(in crate::live) fn listed(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

pub(super) fn name(s: &State, stream: Id) -> &str {
    s.stream(stream).map_or("Unavailable", |w| w.name.as_str())
}

/// How long ago, by the calendar of this computer.
pub(in crate::live) fn ago(at: Time, now: Time) -> String {
    let day = |at| chrono::DateTime::from_timestamp(at, 0).map(|d| d.with_timezone(&chrono::Local));
    let (Some(then), Some(now)) = (day(at), day(now)) else {
        return String::new();
    };
    match (now.date_naive() - then.date_naive()).num_days() {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        days @ 2..=30 => format!("{days} days ago"),
        _ => date(at, now.timestamp()),
    }
}

/// A day, with the year only if it isn't this one.
pub(in crate::live) fn date(at: Time, now: Time) -> String {
    let year = |at, format: &str| {
        let at = chrono::DateTime::from_timestamp(at, 0);
        at.map(|d| d.with_timezone(&chrono::Local).format(format).to_string())
            .unwrap_or_default()
    };
    if year(at, "%Y") == year(now, "%Y") {
        year(at, "%b %-d")
    } else {
        year(at, "%b %-d, %Y")
    }
}

/// What a search has found so far, a line for each kind of thing.
pub(super) fn steps(found: &Found) -> Vec<String> {
    let kinds = [
        (found.changes, "merge request"),
        (found.messages, "message"),
        (found.tickets, "issue"),
        (found.alerts, "alert"),
    ];
    let some = kinds.into_iter().filter(|(n, _)| *n > 0);
    some.map(|(n, one)| number(n, one)).collect()
}

/// What a review is at while a lookup waits for the person.
pub(super) const ASKS: &str = "Waiting for your answer";

/// Whether nothing goes on in a review before the person has answered a lookup.
pub(super) fn waits(s: &State, d: &Discovery) -> bool {
    s.review_turn(d.id).is_none() && !s.review_reads(d.id).is_empty()
}

/// What a turn does right now, as far as it says so.
pub(super) fn doing(task: &domain::Task) -> String {
    let Some(last) = task.activity.last() else {
        return "Thinking…".into();
    };
    if last.contains("review_edit") {
        "Changing the drafts…".into()
    } else if last.contains("events_") || last.contains("find_related") {
        "Looking through your events…".into()
    } else {
        format!("{}…", domain::format_activity_line(last))
    }
}

/// A search, in a line: what it is at.
pub(in crate::live) fn state<'a>(
    s: &State,
    d: &Discovery,
    t: &'a Theme,
) -> (&'static str, Color32) {
    let t: &'a Theme = t;
    match &d.stage {
        Stage::Searching => ("Searching…", t.muted),
        Stage::Failed(_) => ("Didn’t finish", t.danger),
        Stage::Ready if s.review_busy(d.id) => ("Working…", t.muted),
        Stage::Ready if d.drafts.is_empty() && d.rules.is_empty() => ("Nothing found", t.muted),
        Stage::Ready => ("Needs review", t.orange),
        Stage::Confirmed => ("Saved", t.green),
        Stage::Closed => ("Closed", t.muted),
    }
}

/// How many events a review of related ones has, and how many of them only may belong there.
pub(super) fn related(d: &Discovery) -> (usize, usize) {
    let rows = d.drafts.iter().flat_map(|d| &d.evidence);
    let rows = rows.filter(|row| !row.gone);
    let sure = rows.clone().filter(|row| row.sure || row.included).count();
    (sure, rows.count() - sure)
}

pub(super) fn related_line(d: &Discovery) -> String {
    let (sure, possible) = related(d);
    let mut line = number(sure, "related event");
    if possible > 0 {
        let matches = if possible == 1 { "match" } else { "matches" };
        line.push_str(&format!("  ·  {possible} possible {matches}"));
    }
    line
}

/// What a review is about, in a few words.
pub(in crate::live) fn topic(d: &Discovery) -> String {
    match (&d.purpose, d.drafts.as_slice()) {
        (Purpose::Work, _) => "Discover my work".into(),
        (_, [one]) => one.title.clone(),
        _ if d.request.trim().is_empty() => "Related events".into(),
        _ => event::line(&d.request, 200),
    }
}

pub(in crate::live) fn summary(d: &Discovery) -> String {
    match (&d.purpose, d.drafts.len()) {
        (_, 0) => String::new(),
        (Purpose::Work, n) => number(n, "possible workstream"),
        _ => related_line(d),
    }
}

/// What a confirmation has saved.
pub(super) fn saved(done: &Totals) -> Vec<String> {
    let mut parts = vec![];
    if done.created > 0 {
        parts.push(format!("{} created", number(done.created, "workstream")));
    }
    if done.extended > 0 && done.created == 0 {
        parts.push(format!("{} added", number(done.linked, "event")));
    } else if done.extended > 0 {
        parts.push(format!("{} extended", number(done.extended, "workstream")));
    }
    if done.guidelines > 0 {
        parts.push(format!("{} saved", number(done.guidelines, "guideline")));
    }
    if parts.is_empty() {
        parts.push("Saved".into());
    }
    parts
}

/// What an event says: what happened to which item, or for a message the words themselves.
pub(super) fn headline(e: &Event) -> String {
    let kind = e.data.target["v1"]["kind"].as_str().unwrap_or_default();
    let talk = kind.starts_with("message.") || kind.ends_with(".commented");
    if talk && !e.data.body.trim().is_empty() {
        event::byline(e, &e.data.body)
    } else {
        event::headline(e)
    }
}

/// Where a search has looked.
pub(super) fn looked(s: &State, d: &Discovery) -> String {
    let mut text = match d.found.events {
        0 => "There are no events".into(),
        n => format!("I looked through {}", number(n, "event")),
    };
    let names = d.sources.iter().filter_map(|id| s.connection(*id));
    let names: Vec<_> = names.map(|c| c.name.clone()).collect();
    if !names.is_empty() {
        text.push_str(&format!(" from {}", listed(&names)));
    }
    if d.from > 0 {
        text.push_str(&format!(" since {}", date(d.from, domain::now())));
    }
    text + "."
}

/// What the search couldn't look at. For a search without a result, the coordinator puts first
/// where it has looked. The screens say that themselves.
pub(super) fn missing(d: &Discovery) -> Vec<&str> {
    let looked = ["Nothing in ", "There are no events from "];
    let all = d.missing.iter().map(String::as_str);
    all.filter(|note| !looked.iter().any(|start| note.starts_with(start)))
        .collect()
}
