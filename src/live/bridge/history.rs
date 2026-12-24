//! What is here from before a bridge was connected, and the way to more of it.
use super::{
    coverage::{SCAN_ROW_HEIGHT, Slot},
    *,
};
use crate::{
    domain::Time,
    history::{Gap, NOT_YET, Place, Progress, Summary},
};

/// How many lines about places there are at most.
const LINES: usize = 8;

/// Whether an import makes progress, and nothing about the bridge matters more.
pub(super) fn running(c: &Connection) -> bool {
    use Condition::*;
    let now = domain::now();
    c.history.running
        && matches!(
            c.condition(now),
            Connected | Ready | Scanning | CatchingUp | Limited
        )
        && matches!(c.import_summary(now).state, Progress::Running(_))
}

/// "2,841 events"
pub(in crate::live) fn events(n: usize) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    format!("{text} event{}", if n == 1 { "" } else { "s" })
}

/// One line about a place, or about all of them if there is no name.
#[derive(Debug, PartialEq)]
struct Line {
    name: Option<String>,
    /// The dates that it is about.
    dates: String,
    text: String,
    slot: Slot,
}

/// Since when there is something here, from any place. What others lack is in their gaps.
fn first(s: &Summary) -> Option<Time> {
    let from = s.from?;
    let starts = s.places.iter().map(|place| {
        place.gaps.iter().fold(from, |start, gap| {
            if gap.window.from <= start {
                start.max(gap.window.to)
            } else {
                start
            }
        })
    });
    starts.min().or(s.sort_from)
}

/// What isn't here, by place. A gap that all places have is only named once.
fn gaps(places: &[Place]) -> Vec<Line> {
    let line = |name: Option<&str>, gap: &Gap| Line {
        name: name.map(Into::into),
        dates: date::range(gap.window),
        text: gap.why.clone(),
        slot: if gap.lost { Slot::Gap } else { Slot::Partial },
    };
    let mut lines: Vec<Line> = vec![];
    let not_yet = |gap: &&Gap| gap.why == NOT_YET;
    let open = places.iter().flat_map(|place| &place.gaps).filter(not_yet);
    let ends = open.map(|gap| (gap.window.from, gap.window.to));
    if let Some((from, to)) = ends.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))) {
        // After a cancel, the places stop within a window of each other.
        let window = Window { from, to };
        lines.push(line(
            None,
            &Gap {
                window,
                why: NOT_YET.into(),
                lost: false,
            },
        ));
    }
    for place in places {
        for gap in place.gaps.iter().filter(|gap| !not_yet(gap)) {
            let same = |other: &Gap| {
                other.why == gap.why && date::range(other.window) == date::range(gap.window)
            };
            let all = places.iter().all(|place| place.gaps.iter().any(same));
            let name = (!all).then_some(place.label.as_str());
            let line = line(name, gap);
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines
}

/// How far each place is, if some are far ahead of others or have to wait. They take turns, so
/// that a difference of one window means nothing.
fn progress(s: &Summary, window: Time) -> Vec<Line> {
    let reached = s.places.iter().map(|place| place.reached);
    let apart = reached.clone().max().zip(reached.min());
    let differ = apart.is_some_and(|(max, min)| max - min > window);
    let places = s.places.iter();
    let places = places.filter(|place| differ || place.waits_until.is_some());
    let lines = places.map(|place| Line {
        name: Some(place.label.clone()),
        dates: format!("Back to {}", date::short(place.reached)),
        text: match place.waits_until {
            Some(at) => format!("Trying again at {}", date::clock(at)),
            None => events(place.events),
        },
        slot: if place.waits_until.is_some() {
            Slot::Partial
        } else {
            Slot::Complete
        },
    });
    lines.collect()
}

/// What a running import says about itself.
fn news(s: &Summary) -> String {
    let mut text = "Importing…".to_owned();
    let reached = s.places.iter().map(|place| place.reached).max();
    let reached = reached.filter(|at| s.sort_from.is_some_and(|from| *at < from));
    let back = reached.map(|at| format!("back to {}", date::short(at)));
    let found = (s.events > 0).then(|| events(s.events));
    let parts: Vec<_> = found.into_iter().chain(back).collect();
    if !parts.is_empty() {
        text = format!("{text} {}", parts.join(", "));
    }
    text
}

/// The import of a bridge in a line.
pub(in crate::live) struct Glance {
    pub text: String,
    /// How much of it is done, while it runs.
    pub share: Option<f32>,
    /// Whether to offer another try for what is missing.
    pub again: bool,
}

/// None if nothing from before was asked for.
pub(in crate::live) fn glance(c: &Connection) -> Option<Glance> {
    let s = c.import_summary(domain::now());
    let (text, share) = match s.state {
        Progress::NotAsked => return None,
        Progress::Unsupported => ("This bridge can’t import older events.".into(), None),
        Progress::Waiting => ("The import continues when the bridge is back.".into(), None),
        Progress::Running(share) => (news(&s), Some(share.clamp(0., 1.))),
        Progress::Complete => (format!("{} imported", events(s.events)), None),
        Progress::Partial | Progress::Cancelled => {
            let text = format!("{} imported. Some are missing.", events(s.events));
            (text, None)
        }
    };
    let again = share.is_none() && s.can_retry();
    Some(Glance { text, share, again })
}

fn fact(a: &mut Page, name: &str, value: &str) {
    let p = a.ui.painter();
    label(p, a.x, a.y + 12., name, 15., "R", a.t.muted);
    right(p, a.end(), a.y + 12., value, 15., a.t.text);
    a.y += 32.;
}

fn rows(a: &mut Page, lines: &[Line]) {
    let (p, t) = (a.ui.painter().clone(), a.t);
    let named = lines.iter().any(|line| line.name.is_some());
    let widest = |text: fn(&Line) -> &str, most: f32| {
        let widths = lines.iter().map(|line| measure(&p, text(line), 13., "M"));
        widths.fold(0., f32::max).min(most)
    };
    let names = widest(|line| line.name.as_deref().unwrap_or("All"), a.w * 0.28);
    let dates = widest(|line| &line.dates, a.w * 0.4);
    for (i, line) in lines.iter().take(LINES).enumerate() {
        a.rule();
        let row = rect(a.x, a.y, a.w, SCAN_ROW_HEIGHT);
        let mid = row.center().y;
        p.rect_filled(rect(a.x, mid - 3.5, 7., 7.), 2, line.slot.style(t).1);
        let mut left = a.x + 15.;
        if named {
            let name = line.name.as_deref().unwrap_or("All");
            fit(&p, left, mid, name, names + 1., 13., "M", t.text);
            left += names + 14.;
        }
        fit(&p, left, mid, &line.dates, dates + 1., 13., "R", t.muted);
        left += dates + 14.;
        let color = match line.slot {
            Slot::Complete => t.muted,
            slot => slot.text_color(t),
        };
        fit(&p, left, mid, &line.text, a.end() - left, 13., "R", color);
        let name = line.name.as_ref().map(|name| format!("{name}  ·  "));
        let tip = format!("{}{}\n{}", name.unwrap_or_default(), line.dates, line.text);
        a.ui.interact(row, a.ui.scope_id().with(("past", i)), Sense::hover())
            .on_hover_text(tip);
        a.y += SCAN_ROW_HEIGHT;
    }
    if let Some(more) = lines.len().checked_sub(LINES).filter(|more| *more > 0) {
        let text = format!("{more} more");
        label(&p, a.x + 15., a.y + 14., &text, 13., "R", t.muted);
        a.y += SCAN_ROW_HEIGHT;
    }
}

impl Desktop<'_> {
    pub(super) fn history(&mut self, a: &mut Page, c: &Connection) {
        let s = c.import_summary(domain::now());
        let unsupported = c.has_history() == Some(false);
        let asked = c.history.running || c.history.wanted != Lookback::Now;
        if s.places.is_empty() && !(asked && s.sort_from.is_none()) {
            return;
        }
        a.subhead("Event history");
        let going = matches!(s.state, Progress::Running(_) | Progress::Waiting) && !unsupported;
        let (now, done) = ("Importing since", "Imported since");
        match (s.from, s.sort_from) {
            (Some(from), Some(sort_from)) => {
                if going {
                    fact(a, now, &date::long(from));
                } else if !unsupported {
                    fact(a, done, &date::long(first(&s).unwrap_or(from)));
                }
                fact(a, "Automatic sorting from", &date::long(sort_from));
            }
            _ if !unsupported => fact(a, "Import history", &date::name(c.history.wanted)),
            _ => {}
        }
        a.y += 10.;
        if unsupported {
            a.note("This bridge can’t import older events.");
            a.y += 14.;
        } else if going {
            self.importing(a, c, &s);
        } else {
            self.imported(a, c, &s);
        }
    }

    fn importing(&mut self, a: &mut Page, c: &Connection, s: &Summary) {
        self.v.bridge.older = None;
        let (p, t) = (a.ui.painter().clone(), a.t);
        let text = if let Progress::Running(share) = s.state {
            let bar = rect(a.x, a.y, a.w, 4.);
            p.rect_filled(bar, 2, t.hover);
            // Something to see from the start.
            let width = (a.w * share.clamp(0., 1.)).max(4.);
            p.rect_filled(rect(a.x, a.y, width, 4.), 2, t.orange);
            a.y += 16.;
            news(s)
        } else if s.sort_from.is_none() {
            "Starts when the bridge is connected.".into()
        } else {
            "Continues when the bridge is back.".into()
        };
        label(&p, a.x, a.y + 18., &text, 14., "R", t.muted);
        if a.action("Cancel", None, ButtonStyle::Ghost) {
            (self.send)(Command::CancelImport(c.id));
        }
        a.y += 50.;
        let mut lines = progress(s, c.longest());
        lines.extend(gaps(&s.places));
        rows(a, &lines);
    }

    fn imported(&mut self, a: &mut Page, c: &Connection, s: &Summary) {
        let lines = gaps(&s.places);
        if !lines.is_empty() {
            rows(a, &lines);
            a.y += 18.;
        }
        let now = domain::now();
        let before = s.from.unwrap_or(now);
        if let Some(chosen) = &mut self.v.bridge.older {
            let further = |back: &Lookback| back.from(now).is_some_and(|from| from < before);
            let choices = Lookback::CHOICES.into_iter().filter(further);
            let choices: Vec<_> = choices.collect();
            let r = rect(a.x, a.y, date::PERIOD, BTN_MD);
            let picked = date::period(a.ui, a.t, r, "older", *chosen, &choices, Some(before));
            if let Some(back) = picked {
                *chosen = Some(back);
            }
            let back = *chosen;
            let (send, left) = a.action_at(a.end(), "Import", None, primary(back.is_some()));
            let (cancel, _) = a.action_at(left - 8., "Cancel", None, ButtonStyle::Ghost);
            if let Some(back) = back.filter(|_| send) {
                (self.send)(Command::Import(c.id, back));
            }
            if send || cancel {
                self.v.bridge.older = None;
            }
        } else {
            let style = ButtonStyle::Secondary;
            let (older, left) = a.action_at(a.end(), "Import older events", None, style);
            if older {
                let choices = Lookback::CHOICES.into_iter();
                let next = |back: &Lookback| back.from(now).is_some_and(|from| from < before);
                self.v.bridge.older = Some(choices.into_iter().find(next));
            }
            if s.can_retry() && a.action_at(left - 8., "Try again", None, style).0 {
                (self.send)(Command::Import(c.id, Lookback::Now));
            }
            let finished = matches!(s.state, Progress::Complete | Progress::Partial);
            if finished
                && s.events > 0
                && a.t
                    .ghost_button(a.ui, a.x, a.y, BTN_MD, "Discover my work", None)
            {
                self.v.go(Discover);
            }
        }
        a.y += 50.;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::DAY;

    const NOW: Time = 1000 * DAY;

    fn gap(from: Time, to: Time, why: &str) -> Gap {
        Gap {
            window: Window { from, to },
            why: why.into(),
            lost: why == "Too old.",
        }
    }
    fn place(name: &str, reached: Time, gaps: Vec<Gap>) -> Place {
        Place {
            id: name.into(),
            label: name.into(),
            since: reached,
            reached,
            sort_from: NOW,
            fraction: 0.,
            events: 3,
            gaps,
            waits_until: None,
        }
    }
    fn summary(places: Vec<Place>) -> Summary {
        Summary {
            from: Some(NOW - 30 * DAY),
            sort_from: Some(NOW),
            since: None,
            state: Progress::Partial,
            events: 0,
            places,
        }
    }

    #[test]
    fn numbers_are_grouped() {
        let texts = [0, 1, 999, 1000, 2841, 1_234_567].map(events);
        let wanted = "0 events|1 event|999 events|1,000 events|2,841 events|1,234,567 events";
        assert_eq!(texts.join("|"), wanted);
    }

    #[test]
    fn the_first_date_leaves_out_what_no_place_has() {
        let old = || gap(NOW - 30 * DAY, NOW - 20 * DAY, "Too old.");
        let hole = gap(NOW - 9 * DAY, NOW - 7 * DAY, "Busy.");
        let from = |places| first(&summary(places));
        let all = || place("a", NOW, vec![hole.clone()]);
        assert_eq!(from(vec![all()]), Some(NOW - 30 * DAY));
        let short = || place("b", NOW, vec![old(), hole.clone()]);
        assert_eq!(from(vec![short(), short()]), Some(NOW - 20 * DAY));
        assert_eq!(from(vec![short(), all()]), Some(NOW - 30 * DAY));
    }

    #[test]
    fn a_gap_that_all_places_have_is_named_once() {
        let old = || gap(NOW - 30 * DAY, NOW - 20 * DAY, "Too old.");
        let busy = gap(NOW - 9 * DAY, NOW - 7 * DAY, "Busy.");
        let places = [
            place("a", NOW, vec![old()]),
            place("b", NOW, vec![old(), busy]),
        ];
        let lines = gaps(&places);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!((&lines[0].name, &*lines[0].text), (&None, "Too old."));
        assert_eq!(lines[0].slot, Slot::Gap);
        assert_eq!(lines[1].name.as_deref(), Some("b"));
        assert_eq!(lines[1].slot, Slot::Partial);

        // After a cancel, places that take turns are a window apart.
        let left = |day| gap(NOW - 30 * DAY, NOW - day * DAY, NOT_YET);
        let places = [
            place("a", NOW, vec![left(5)]),
            place("b", NOW, vec![left(6)]),
        ];
        let lines = gaps(&places);
        assert_eq!(lines.len(), 1, "{lines:?}");
        let window = left(5).window;
        assert_eq!(lines[0].dates, date::range(window));
    }

    #[test]
    fn places_are_listed_only_when_they_are_far_apart_or_wait() {
        let mut s = summary(vec![
            place("a", NOW - 6 * DAY, vec![]),
            place("b", NOW - 5 * DAY, vec![]),
        ]);
        assert!(progress(&s, DAY).is_empty());
        s.places[0].reached = NOW - 9 * DAY;
        let lines = progress(&s, DAY);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "3 events");
        s.places[0].reached = NOW - 5 * DAY;
        s.places[1].waits_until = Some(NOW + 60);
        let lines = progress(&s, DAY);
        assert_eq!(lines.len(), 1);
        let again = format!("Trying again at {}", date::clock(NOW + 60));
        assert_eq!(
            (lines[0].name.as_deref(), &lines[0].text),
            (Some("b"), &again)
        );
    }
}
