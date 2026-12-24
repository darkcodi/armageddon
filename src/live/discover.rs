//! What to look at when the Sorting Hat looks for the person's work: which accounts, and since when.
use super::*;
use crate::{
    discovery::{Discovery, Purpose, Stage},
    event,
    history::{DAY, Lookback, Progress},
    setup::{Readiness, Setup},
};
use domain::Time;
use shape::{date, thousands};

/// How far back it looks in the regular app, until the person says otherwise.
const USUAL: Lookback = Lookback::Days(14);
/// How long the button waits for the search that it has asked for.
const ANSWER: f64 = 2.;

/// The choices for one search. They change nothing else: neither imports nor sorting.
#[derive(Default)]
pub(super) struct Choices {
    /// Accounts that are left out, so that a new one is in.
    pub without: BTreeSet<Id>,
    /// None for the usual period.
    pub back: Option<Lookback>,
    /// Whether the page has asked if Claude Code can be used, since it was opened.
    pub asked: bool,
    /// Whether Enter was pressed and is for the page's own button.
    pub enter: bool,
    /// When a search was asked for, and the notice that there was before. Another one means that
    /// it was refused.
    sent: Option<(f64, String)>,
}

impl Choices {
    /// Those that the setup has kept. The coordinator asks about Claude Code by itself there.
    pub fn kept(setup: &Setup) -> Self {
        Self {
            without: setup.without.iter().copied().collect(),
            back: Some(setup.back),
            asked: true,
            ..Self::default()
        }
    }
}

/// What the person has pressed.
pub(super) enum Chosen {
    /// Look at these accounts, never none, since then.
    Find { sources: Vec<Id>, from: Time },
    /// Import older events of these first.
    Import(Vec<Id>),
    /// Ask these again for what is missing of what they were to import.
    Again(Vec<Id>),
}

const NEVER: &str = "Not connected";

/// How an account stands for a period, in a few words. None when all of it is here.
fn state(c: &Connection, from: Time, now: Time) -> Option<String> {
    if never(c) {
        return Some(NEVER.into());
    }
    let import = c.import_summary(now);
    if matches!(import.state, Progress::Running(_)) {
        return Some("Importing…".into());
    }
    let gaps = import.places.iter().flat_map(|place| &place.gaps);
    let gap = gaps.filter(|gap| gap.window.to > from);
    if let Some(gap) = gap.max_by_key(|gap| gap.window.to) {
        let (first, last) = (
            date(gap.window.from.max(from), now),
            date(gap.window.to, now),
        );
        return Some(if first == last {
            format!("Without {first}")
        } else {
            format!("Without {first} – {last}")
        });
    }
    // A day that has only begun counts as a whole one.
    let since = import.since.filter(|since| *since > from + DAY)?;
    Some(format!("Since {}", date(since, now)))
}

/// Whether the bridge has never signed in.
fn never(c: &Connection) -> bool {
    c.wire.is_some() && c.account.is_empty()
}

/// Whether something from this period is missing that another try could bring.
fn can_retry(c: &Connection, from: Time, now: Time) -> bool {
    let import = c.import_summary(now);
    let mut gaps = import.places.iter().flat_map(|place| &place.gaps);
    import.can_retry() && gaps.any(|gap| !gap.lost && gap.window.to > from)
}

/// The periods to choose from, beside a date of one's own.
const PERIODS: [Lookback; 5] = [
    Lookback::Days(1),
    Lookback::Days(7),
    Lookback::Days(14),
    Lookback::Days(30),
    Lookback::Days(90),
];

impl Desktop<'_> {
    /// The review of the person's work that is open and has something in it. A new search can't
    /// begin before it is saved or closed.
    pub(super) fn open_work(&self) -> Option<Id> {
        let something = |d: &&Discovery| {
            d.stage == Stage::Searching || !d.drafts.is_empty() || !d.rules.is_empty()
        };
        // One that the person has just left can take a moment to close.
        let open = |d: &&Discovery| d.open() && self.v.left != Some(d.id);
        let mut open = self.s.reviews.iter().filter(open);
        let d = open.find(|d| d.purpose == Purpose::Work && something(d))?;
        Some(d.id)
    }

    /// Goes to the options for a search, or to what the last one has left to review.
    pub(super) fn discover_work(&mut self) {
        let next = self.open_work().map_or(Discover, Drafts);
        self.v.go(next);
    }

    /// The page of the regular app.
    pub(super) fn discover(&mut self, a: &mut Page) {
        if let Some(id) = self.open_work() {
            self.v.go(Drafts(id));
            return;
        }
        let mut choices = std::mem::take(&mut self.v.discover);
        let chosen = self.choose_work(a, &mut choices);
        self.v.discover = choices;
        match chosen {
            Some(Chosen::Find { sources, from }) => {
                (self.send)(Command::FindWork { sources, from });
            }
            Some(Chosen::Import(ids)) => {
                let back = self.v.discover.back.unwrap_or(USUAL);
                for id in ids {
                    (self.send)(Command::Import(id, back));
                }
            }
            Some(Chosen::Again(ids)) => {
                for id in ids {
                    (self.send)(Command::Import(id, Lookback::Now));
                }
            }
            None => {}
        }
    }

    /// The options and their button. It only says what was chosen, so the setup can keep them in
    /// its own way.
    pub(super) fn choose_work(&mut self, a: &mut Page, choices: &mut Choices) -> Option<Chosen> {
        let (t, p, s) = (a.t, a.ui.painter().clone(), self.s);
        let now = domain::now();
        if !std::mem::replace(&mut choices.asked, true) {
            (self.send)(Command::CheckAgent);
        }
        let mid = a.x + a.w / 2.;
        a.w = a.w.min(500.);
        a.x = mid - a.w / 2.;
        a.y += (a.ui.clip_rect().height() * 0.08).max(20.);
        sorting_hat(&p, pos2(mid, a.y), 4.7, t.dark);
        a.y += 66.;
        let title = "What have you been working on?";
        p.text(
            pos2(mid, a.y),
            Align2::CENTER_CENTER,
            title,
            font(23., "B"),
            t.text,
        );
        a.y += 40.;
        if s.connections.is_empty() {
            if self.button(a, "Connect bridge", true, false) {
                self.v.go(Bridges);
            }
            return None;
        }

        let back = choices.back.unwrap_or(USUAL);
        let mut from = back.from(now).unwrap_or(now);
        let mut counts = BTreeMap::<Id, usize>::new();
        for e in s
            .events
            .iter()
            .filter(|e| e.data.at >= from && e.data.at <= now)
        {
            *counts.entry(e.connection).or_default() += usize::from(!event::gone(e));
        }
        let height = 48.;
        // In a low window, many accounts scroll, so that the button stays in view.
        let above = a.y - a.ui.max_rect().top();
        let room = (a.ui.clip_rect().height() - above - 220.).max(3.5 * height);
        let whole = height * s.connections.len() as f32;
        let box_r = rect(a.x, a.y, a.w, whole.min(room));
        p.rect(box_r, RADIUS_LG, t.pop, (1., t.line), StrokeKind::Inside);
        let mut list =
            a.ui.new_child(UiBuilder::new().max_rect(box_r).id_salt("accounts"));
        list.set_clip_rect(box_r.intersect(a.ui.clip_rect()));
        let (mut sources, mut partly, mut events) = (vec![], vec![], 0);
        let mut importing = false;
        // The rows are only painted, so it would shrink to no width and miss the wheel.
        let scroll = ScrollArea::vertical().auto_shrink(false);
        scroll.show(&mut list, |ui| {
            let p = ui.painter().clone();
            let top = ui.max_rect().top();
            ui.set_min_height(whole);
            for (i, c) in s.connections.iter().enumerate() {
                let r = rect(a.x, top + i as f32 * height, a.w, height);
                let on = !choices.without.contains(&c.id);
                if t.hit(ui, r.shrink(3.), &format!("account-{}", c.id)) {
                    if on {
                        choices.without.insert(c.id);
                    } else {
                        choices.without.remove(&c.id);
                    }
                }
                if i > 0 {
                    t.rule(&p, r.left() + 46., r.top(), r.width() - 46.);
                }
                let n = counts.get(&c.id).copied().unwrap_or(0);
                let state = state(c, from, now);
                if on {
                    sources.push(c.id);
                    events += n;
                    importing |= state.as_deref() == Some("Importing…");
                    partly.extend(state.is_some().then_some(c));
                }
                let cy = r.center().y;
                t.tick(&p, pos2(r.left() + 23., cy), Some(on), false);
                let glyph = events::source_icon(c.builtin().unwrap_or(c.source));
                icon(&p, glyph, pos2(r.left() + 57., cy), 19., t.text);
                let state = state.as_deref().unwrap_or("Ready");
                let many = if n == 1 { "event" } else { "events" };
                let text = if state == NEVER {
                    state.to_owned()
                } else {
                    format!("{} {many}  ·  {state}", thousands(n))
                };
                crate::ui::right(&p, r.right() - 16., cy, &text, 14., t.muted);
                let width = r.width() - 100. - measure(&p, &text, 14., "R");
                let color = if on { t.text } else { t.muted };
                let name = visible(&p, &c.name, false);
                fit(&p, r.left() + 77., cy, &name, width, 15., "M", color);
            }
        });
        a.y = box_r.bottom() + 20.;

        // One button. What stands in its way takes its place, and says why above it.
        let mut import = vec![];
        let mut why = String::new();
        let mut ready = !sources.is_empty() && events > 0;
        let (mut check, mut checking) = (false, false);
        match &s.readiness {
            Readiness::Not(text) => {
                why.clone_from(text);
                check = true;
            }
            _ if !sources.is_empty() && events == 0 => {
                let can =
                    |c: &&&Connection| c.enabled && !never(c) && c.has_history() != Some(false);
                import = partly.iter().filter(can).map(|c| c.id).collect();
                why = if importing {
                    "Your events are still on their way.".into()
                } else {
                    "There are no events from this period.".into()
                };
            }
            Readiness::Unsure(text) => why.clone_from(text),
            Readiness::Unknown | Readiness::Checking => (ready, checking) = (false, true),
            Readiness::Ready => {}
        }
        if why.is_empty() && !partly.is_empty() {
            let names: Vec<_> = partly.iter().map(|c| c.name.clone()).collect();
            why = match names.as_slice() {
                all if all.len() > 3 => "Some older events may be missing.".into(),
                [first @ .., last] if !first.is_empty() => {
                    let first = first.join(", ");
                    format!("Some events from {first} and {last} may be missing.")
                }
                _ => format!("Some events from {} may be missing.", names.join("")),
            };
        }
        let again = |c: &&&Connection| !importing && can_retry(c, from, now);
        let again: Vec<_> = partly.iter().filter(again).map(|c| c.id).collect();
        let mut chosen = None;
        if !why.is_empty() {
            let why = visible(&p, &why, false);
            let mut width = a.w - 4.;
            if !check && !again.is_empty() {
                let (end, cy) = (a.end() + 4., a.y + 5.);
                let (hit, left) = shape::link(a.ui, t, end, cy, "Try again", "again", t.orange);
                chosen = hit.then_some(Chosen::Again(again));
                width = left - a.x - 10.;
            }
            a.y = para(&p, a.x + 2., a.y - 6., width, &why, 14., t.muted) + 14.;
        }

        let time = a.ui.input(|i| i.time);
        choices.sent.take_if(|(at, notice)| {
            time > *at + ANSWER || !s.notice.is_empty() && s.notice != *notice
        });
        let r = rect(a.x, a.y, date::PERIOD, BTN_LG);
        if let Some(back) = date::period(a.ui, t, r, "period", Some(back), &PERIODS, None) {
            choices.back = Some(back);
            // A date that was typed counts for the click that has left its field.
            from = back.from(now).unwrap_or(now);
        }
        if checking {
            let left = a.end() - a.action_width("Discover my work", None);
            let at = pos2(left - 28., r.center().y);
            thinking_dots(a.ui, &p, at, 5.5, 1.7, 2.4, t.muted);
        }
        let free = choices.sent.is_none();
        if check {
            if self.button(a, "Try again", true, choices.enter) {
                (self.send)(Command::CheckAgent);
            }
        } else if !importing && !import.is_empty() {
            if self.button(a, "Import older events", free, choices.enter) {
                choices.sent = Some((time, s.notice.clone()));
                return Some(Chosen::Import(import));
            }
        } else if self.button(a, "Discover my work", ready && free, choices.enter) {
            choices.sent = Some((time, s.notice.clone()));
            a.ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(ANSWER));
            return Some(Chosen::Find { sources, from });
        }
        chosen
    }

    fn button(&self, a: &mut Page, name: &str, ready: bool, enter: bool) -> bool {
        let width = a.action_width(name, None);
        let r = rect(a.end() - width, a.y, width, BTN_LG);
        a.y += BTN_LG;
        a.t.button(a.ui, r, name, None, primary(ready)) || ready && enter
    }
}

/// The field on the page of a workstream's events for what to look for.
#[derive(Default)]
pub(super) struct Finding {
    text: String,
    begun: bool,
    sent: Option<Sent>,
}

struct Sent {
    /// The last review then. The next one that is for the workstream opens.
    after: Id,
    at: f64,
    /// The notice that there was before. Another one means that the search was refused.
    notice: String,
}

impl Live {
    /// Goes to the review that a workstream's events page has asked for.
    pub(super) fn sync_finding(&mut self, s: &State) {
        let sent = self.finding.as_ref().and_then(|f| f.sent.as_ref());
        let Some(after) = sent.map(|sent| sent.after) else {
            return;
        };
        let Events(Some(stream)) = self.screen else {
            return;
        };
        let its = Purpose::Related(Some(stream));
        let mut new = s.reviews.iter().filter(|d| d.id > after);
        if let Some(d) = new.find(|d| d.purpose == its) {
            self.finding = None;
            self.go(Drafts(d.id));
        }
    }
}

impl Desktop<'_> {
    /// The way to related events for a workstream: a quiet button at the right end, and then a
    /// field that opens above the list. What to look for is optional, since the workstream has
    /// events to start from.
    pub(super) fn find_related(&mut self, a: &mut Page, stream: Id) {
        if self.s.stream(stream).is_none_or(|w| w.archived) {
            return;
        }
        let t = a.t;
        let Some(finding) = &mut self.v.finding else {
            let name = "Find related events";
            let r = rect(a.x, a.y + 6., a.w, BTN_MD);
            let width = a.action_width(name, Some(Icon::Search));
            let r = rect(r.right() - width, r.top(), width, BTN_MD);
            if t.button(a.ui, r, name, Some(Icon::Search), ButtonStyle::Ghost) {
                self.v.finding = Some(Finding::default());
                a.ui.ctx().request_repaint();
            }
            return;
        };
        a.y += 14.;
        let (time, notice) = (a.ui.input(|i| i.time), &self.s.notice);
        finding.sent.take_if(|sent| {
            !notice.is_empty() && (*notice != sent.notice || time > sent.at + ANSWER)
        });
        let waits = finding.sent.is_some();
        let width = a.action_width("Find", None);
        let r = rect(a.x, a.y, a.w - width - 10., 46.);
        let hint = "What should I look for?";
        let field = t.input(a.ui, r, "find-related", &mut finding.text, hint, false);
        if !finding.begun {
            finding.begun = true;
            field.request_focus();
        }
        let enter = field.lost_focus() && a.ui.input(|i| i.key_pressed(Key::Enter));
        let r = rect(a.end() - width, a.y + 3., width, BTN_LG);
        let find = t.button(a.ui, r, "Find", None, primary(!waits));
        a.y += 46.;
        if (find || enter) && !waits {
            finding.sent = Some(Sent {
                after: self.s.reviews.last().map_or(0, |d| d.id),
                at: time,
                notice: notice.clone(),
            });
            a.ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(ANSWER));
            let text = finding.text.trim().to_owned();
            let stream = Some(stream);
            (self.send)(Command::FindRelated { stream, text });
        } else if a.ui.input(|i| i.key_pressed(Key::Escape)) {
            self.v.finding = None;
        }
    }
}
