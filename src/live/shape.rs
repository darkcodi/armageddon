//! The shared review: what a search has found, for the person to shape before any of it is saved.
//! It draws into a rectangle that it is given, so the setup can show it without a sidebar. Every
//! edit names the revision that was drawn, and the coordinator refuses one for older drafts.
use super::*;
use crate::{
    discovery::{
        Activity, Change as Edit, Discovery, Draft, Evidence, Found, Goal, Purpose, Remark, Rule,
        Stage, Totals,
    },
    event,
    related::counts,
    splunk,
};
use domain::{Event, Time};

mod card;
mod parts;
mod plan;
mod rows;
mod talk;
mod words;

use parts::*;
pub(super) use parts::{Item, centered, choose, link};
pub(super) use plan::Plan;
use words::*;
pub(super) use words::{date, listed, number, state, summary, thousands, topic};

/// The height of a draft, of an event in it, and what the box around them leaves at its sides.
const DRAFT: f32 = 66.;
const EVENT: f32 = 52.;
const PAD: f32 = 16.;
/// Where titles start, after the checkbox.
const TEXT: f32 = 46.;
const COMPOSER: f32 = 50.;
/// How long a changed draft stays lit. It doesn't fade, so it is no motion for anybody.
const LIT: f64 = 3.;
/// How long to wait for the answer to an edit before the next one goes out anyway.
const ANSWER: f64 = 1.;
/// The least height that a review makes sense in, below a lookup that waits.
const REVIEW: f32 = 340.;
/// The most of an event's text that a row opens to, in bytes.
const BODY: usize = 6000;

/// What the person does in a review that isn't in its record.
#[derive(Default)]
pub(super) struct Shaping {
    /// The review that all of this is about, except for the messages.
    id: Id,
    /// Drafts whose events show, and the event among them whose text does.
    open: BTreeSet<Id>,
    event: Option<(Id, Id)>,
    rename: Option<Rename>,
    rules: Vec<Rewrite>,
    /// How high the cards of the lookups that wait are together.
    asks: f32,
    /// What they are writing to the Sorting Hat, by review.
    messages: BTreeMap<Id, Note>,
    /// Whether the earlier turns of the talk show.
    talk: bool,
    /// What a draft's row says, for as long as the draft stays the same.
    looks: BTreeMap<Id, Look>,
    /// The last revision that was drawn, and since when newer drafts are lit.
    seen: u64,
    lit: Option<(u64, f64)>,
    /// Whether what is lit still has to come into view. The person sees their own edits.
    reveal: bool,
    /// Whether there were drafts then. The first ones aren't news.
    begun: bool,
    /// The edit that has no answer yet. What is clicked before that comes waits for it, and is
    /// meant for the drafts with that edit.
    sent: Option<Sent>,
    next: Vec<Act>,
}

struct Sent {
    revision: u64,
    at: f64,
    /// Whether the person sees by themselves what it changes. An undo can change any draft, and
    /// so does a confirmation that finds them out of date.
    seen: bool,
    /// The notice that there was before. Another one means that the edit was refused.
    notice: String,
}

struct Rename {
    draft: Id,
    text: String,
    /// It has had the focus.
    begun: bool,
    /// It was sent. The field stays until the draft is called so.
    saving: bool,
}

/// A guideline in the person's own words.
struct Rewrite {
    rule: Id,
    name: String,
    text: String,
    saving: bool,
}

#[derive(Default)]
struct Note {
    text: String,
    sent: Option<Said>,
}

/// A message that isn't in the talk yet. If it is refused, the field gets it back.
struct Said {
    text: String,
    /// How many remarks of theirs had the same words before.
    before: usize,
    at: f64,
    notice: String,
}

struct Look {
    revision: u64,
    counts: String,
    last: Time,
    /// The events that surely belong there and those that only may, as places in the draft's
    /// evidence. The newest first.
    sure: Vec<usize>,
    possible: Vec<usize>,
}

enum Act {
    Edit(Vec<Edit>),
    Undo,
    Confirm,
}

/// How the person leaves a review. What that means is for the page around it to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Leave {
    /// Back to the options of the search. It has left no drafts.
    Options,
    /// Without saving anything.
    Finish,
}

impl Look {
    fn new(s: &State, draft: &Draft) -> Self {
        let events: Vec<Option<&Event>> = draft
            .evidence
            .iter()
            .map(|row| splunk::event(&s.events, row.event))
            .collect();
        let at = |i: &usize| events[*i].map_or(0, |e| e.data.at);
        let mut rows: Vec<usize> = (0..draft.evidence.len()).collect();
        rows.sort_by_key(|i| std::cmp::Reverse((at(i), draft.evidence[*i].event)));
        let any = draft.evidence.iter().any(|row| row.included);
        let counted = |i: &&usize| draft.evidence[**i].included || !any;
        let last = rows.iter().find(counted).map_or(0, at);
        let included = rows.iter().filter(|i| draft.evidence[**i].included);
        let counts = counts(included.filter_map(|i| events[*i])).to_string();
        let (sure, possible) = rows.into_iter().partition(|i| draft.evidence[*i].sure);
        Self {
            revision: draft.revision,
            counts,
            last,
            sure,
            possible,
        }
    }
}

impl Shaping {
    /// Starts over for another review. What was written to the Sorting Hat stays with its own.
    fn turn_to(&mut self, d: &Discovery) {
        if self.id == d.id {
            return;
        }
        *self = Self {
            id: d.id,
            seen: d.revision,
            messages: std::mem::take(&mut self.messages),
            ..Default::default()
        };
    }
    /// For the pictures: opens the first draft, or shows the last edit as one that just came.
    pub(super) fn show(&mut self, s: &State, edited: bool) {
        let Some(d) = s.reviews.last() else {
            return;
        };
        self.turn_to(d);
        self.begun = true;
        if edited {
            self.seen = d.revision.saturating_sub(2);
        } else {
            self.open.extend(d.drafts.first().map(|d| d.id));
        }
    }
    /// The name that the person has typed for a draft and that isn't saved.
    fn unsaved(&mut self, d: &Discovery) -> Option<Edit> {
        let rename = self.rename.as_mut().filter(|r| !r.saving)?;
        let title = rename.text.trim();
        let draft = d.draft(rename.draft)?;
        if title.is_empty() || title == draft.title {
            self.rename = None;
            return None;
        }
        let edit = Edit::Rename {
            draft: draft.id,
            title: title.into(),
        };
        rename.saving = true;
        Some(edit)
    }
    fn rule_unsaved(&self, d: &Discovery) -> bool {
        self.rules.iter().any(|edit| {
            let mut rules = d.rules.iter();
            rules.any(|r| r.id == edit.rule && (r.text != edit.text || r.name != edit.name))
        })
    }
    /// Whether to light up what changed at a revision.
    pub(super) fn is_lit(&self, fresh: bool, revision: u64) -> bool {
        fresh && self.lit.is_some_and(|(since, _)| revision > since)
    }
}

impl Desktop<'_> {
    /// The page for a review in the regular app.
    pub(super) fn drafts_page(&mut self, ui: &mut Ui, t: &Theme, r: Rect, id: Id) {
        let leave = self.shape(ui, t, r, id);
        let work = self
            .s
            .discovery(id)
            .is_none_or(|d| d.purpose == Purpose::Work);
        if let Some(leave) = leave {
            self.v.left = Some(id);
            (self.send)(Command::CloseReview(id));
            self.v.go(match (self.stream_of(Drafts(id)), leave) {
                (Some(stream), _) => Chat(stream),
                _ if leave == Leave::Options && work => Discover,
                _ => self.v.before,
            });
        }
    }

    /// Draws a review into `r`, whatever is around it, and says when the person leaves it. The
    /// caller then closes it. The notice of a refused edit is for the caller to show, too.
    pub(super) fn shape(&mut self, ui: &mut Ui, t: &Theme, r: Rect, id: Id) -> Option<Leave> {
        let s = self.s;
        let d = s.discovery(id);
        if let Some(d) = d {
            self.v.shape.turn_to(d);
        }
        let r = self.asks_above(ui, t, r, id)?;
        let width = (r.width() - 80.).min(720.);
        let clip = r.intersect(ui.clip_rect());
        let mut inner = ui.new_child(UiBuilder::new().max_rect(r).id_salt(("review", id)));
        inner.set_clip_rect(clip);
        let a = &mut Page {
            ui: &mut inner,
            t,
            x: r.center().x - width / 2.,
            y: r.top(),
            w: width,
        };
        let Some(d) = d else {
            blank(a, r, "This review isn’t there any more", "");
            return None;
        };
        self.settle(a.ui, d);
        let bare = d.drafts.is_empty() && d.rules.is_empty() && d.undo.is_empty();
        match &d.stage {
            Stage::Confirmed => self.saved(a, r, d),
            Stage::Closed => blank(a, r, "Nothing was saved", ""),
            Stage::Searching if bare => return self.searching(a, r, d),
            Stage::Failed(why) if bare => return self.ended(a, r, d, why),
            Stage::Ready if bare => return self.nothing(a, r, d),
            _ => return self.drafts(a, r, d),
        }
        None
    }

    /// The lookups for a review that wait for the person's word. They are ordinary cards, and
    /// each can be folded.
    fn asks(&mut self, a: &mut Page, id: Id) {
        for q in self.s.review_reads(id) {
            if self.v.pinned_cards.get(&q.id).copied().unwrap_or(true) {
                self.pinned_card(a, q);
            } else {
                self.collapsed_card(a, q);
            }
        }
    }

    /// Shows them above the review, and returns the room below. In a low window they have the
    /// page for themselves, until they are answered or folded.
    fn asks_above(&mut self, ui: &mut Ui, t: &Theme, mut r: Rect, id: Id) -> Option<Rect> {
        let reads = self.s.review_reads(id);
        if reads.is_empty() {
            return Some(r);
        }
        let room = (r.height() - REVIEW).max(60.);
        let open = |id| self.v.pinned_cards.get(&id).copied().unwrap_or(true);
        let alone = self.v.shape.asks > room && reads.iter().any(|q| open(q.id));
        let height = if alone { r.height() } else { room };
        let area = Rect::from_min_size(r.min, vec2(r.width(), height));
        let mut above = ui.new_child(UiBuilder::new().max_rect(area).id_salt("lookups"));
        let (end, ()) = setup::page(&mut above, t, area, 720., |a| {
            a.y += 20.;
            self.asks(a, id);
        });
        let height = end - r.top();
        if (height - self.v.shape.asks).abs() > 0.5 {
            self.v.shape.asks = height;
            ui.ctx().request_discard("a lookup has another height");
        }
        r.min.y = end.min(area.bottom());
        (!alone).then_some(r)
    }

    /// Takes in what the coordinator has made of the last edit.
    fn settle(&mut self, ui: &Ui, d: &Discovery) {
        let now = ui.input(|i| i.time);
        let own = self.take_answer(ui, d, now);
        let v = &mut self.v.shape;
        v.looks.retain(|id, _| d.draft(*id).is_some());
        v.open.retain(|id| d.draft(*id).is_some());
        // A field closes once what was typed is saved. If that was refused, it stays.
        let waits = v.sent.is_some();
        if let Some(rename) = &mut v.rename {
            let title = d.draft(rename.draft).map(|d| d.title.as_str());
            if title.is_none() || rename.saving && title == Some(rename.text.trim()) {
                v.rename = None;
            } else {
                rename.saving &= waits;
            }
        }
        v.rules.retain_mut(|edit| {
            let rule = d.rules.iter().find(|r| r.id == edit.rule);
            let same = |r: &Rule| r.text == edit.text.trim() && r.name == edit.name.trim();
            let open = rule.is_some_and(|r| !(edit.saving && same(r)));
            edit.saving &= waits;
            open
        });
        if v.seen != d.revision && v.begun {
            v.lit = Some((v.seen, now));
            v.reveal = !own;
        }
        v.seen = d.revision;
        if !v.begun && !d.drafts.is_empty() {
            v.begun = true;
            // What belongs to one thing has one draft, and that is what there is to look at.
            if let [one] = d.drafts.as_slice() {
                v.open.insert(one.id);
            }
        }
        if let Some((_, since)) = v.lit {
            let left = since + LIT - now;
            if left <= 0. {
                // A notice can be about what is lit.
                if self.s.notice.is_empty() {
                    v.lit = None;
                }
            } else {
                ui.ctx()
                    .request_repaint_after(Duration::from_secs_f64(left));
            }
        }
    }

    /// Whether the drafts have changed by what the person did last.
    fn take_answer(&mut self, ui: &Ui, d: &Discovery, now: f64) -> bool {
        let v = &mut self.v.shape;
        let Some(sent) = &v.sent else {
            return false;
        };
        let refused = !self.s.notice.is_empty() && self.s.notice != sent.notice;
        let same = d.revision == sent.revision;
        if same && !refused && now < sent.at + ANSWER {
            return false;
        }
        let done = d.revision == sent.revision + 1;
        let own = done && sent.seen;
        v.sent = None;
        for act in std::mem::take(&mut v.next) {
            // What waited was meant for the drafts with that one edit. A check mark also makes
            // sense without it, but the person hasn't seen what they would confirm then.
            if done || same && matches!(act, Act::Edit(_)) {
                self.act(ui, d, act);
            }
        }
        own
    }

    fn act(&mut self, ui: &Ui, d: &Discovery, act: Act) {
        let v = &mut self.v.shape;
        if v.sent.as_ref().is_some_and(|s| s.revision == d.revision) {
            v.next.push(act);
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(ANSWER));
            return;
        }
        v.sent = Some(Sent {
            revision: d.revision,
            at: ui.input(|i| i.time),
            seen: matches!(act, Act::Edit(_)),
            notice: self.s.notice.clone(),
        });
        let (id, revision) = (d.id, d.revision);
        (self.send)(match act {
            Act::Edit(changes) => Command::EditReview {
                id,
                revision,
                changes,
            },
            Act::Undo => Command::UndoReview { id, revision },
            Act::Confirm => Command::ConfirmReview { id, revision },
        });
    }
    fn edit(&mut self, ui: &Ui, d: &Discovery, edit: Edit) {
        self.act(ui, d, Act::Edit(vec![edit]));
    }

    fn searching(&mut self, a: &mut Page, r: Rect, d: &Discovery) -> Option<Leave> {
        let t = a.t;
        let title = match d.purpose {
            Purpose::Work => "Discovering your work…",
            Purpose::Related(_) => "Looking for related events…",
        };
        blank(a, r, title, "");
        let p = a.ui.painter().clone();
        let mut done = steps(&d.found);
        let asks = waits(self.s, d);
        let now = if asks {
            ASKS
        } else if d.found.connecting {
            "Connecting them"
        } else {
            "Looking through your events"
        };
        done.push(now.into());
        let last = done.len() - 1;
        let widths = done.iter().map(|step| measure(&p, step, 15., "R"));
        let width = widths.fold(0., f32::max) + 30.;
        let x = r.center().x - width / 2.;
        for (i, step) in done.iter().enumerate() {
            let cy = a.y + 12.;
            let color = if i == last {
                mark(a.ui, t, asks, pos2(x + 8., cy + 1.));
                t.text
            } else {
                icon(&p, Icon::Check, pos2(x + 8., cy), 15., t.green);
                t.muted
            };
            label(&p, x + 30., cy, step, 15., "R", color);
            a.y += 31.;
        }
        a.y += 22.;
        // One more click right after another was meant for the page before.
        let again = a.ui.input(|i| {
            let (p, button) = (&i.pointer, PointerButton::Primary);
            p.button_double_clicked(button) || p.button_triple_clicked(button)
        });
        let cancel = middle(a, r, "Cancel", ButtonStyle::Ghost) && !again;
        cancel.then_some(Leave::Options)
    }

    fn ended(&mut self, a: &mut Page, r: Rect, d: &Discovery, why: &str) -> Option<Leave> {
        let why = visible(a.ui.painter(), why, false).into_owned();
        blank(a, r, "The search ended early", &why);
        if middle(a, r, "Try again", ButtonStyle::Primary) {
            (self.send)(Command::RetryReview(d.id));
        }
        a.y += 10.;
        let (name, leave) = match d.purpose {
            Purpose::Work => ("Change what to look at", Leave::Options),
            Purpose::Related(_) => ("Close", Leave::Finish),
        };
        middle(a, r, name, ButtonStyle::Ghost).then_some(leave)
    }

    fn nothing(&mut self, a: &mut Page, r: Rect, d: &Discovery) -> Option<Leave> {
        let detail = looked(self.s, d);
        let detail = visible(a.ui.painter(), &detail, false).into_owned();
        let bottom = r.bottom() - 26.;
        let foot = bottom - self.foot_height(a, d);
        let above = Rect::from_min_max(r.min, pos2(r.right(), foot));
        let title = match d.purpose {
            Purpose::Work => "I didn’t find ongoing work",
            Purpose::Related(_) => "I didn’t find related events",
        };
        blank(a, above, title, &detail);
        a.y -= 22.;
        left_out(a, d, true);
        a.y += 22.;
        // As far back as makes sense, a step at a time.
        let days = (d.to - d.from) / 86_400;
        let more = [30, 90, 365].into_iter().find(|more| *more > days + 1);
        if let Some(more) = more.filter(|_| d.purpose == Purpose::Work) {
            let name = format!("Look back {more} days");
            if middle(a, r, &name, ButtonStyle::Primary) {
                (self.send)(Command::WidenReview {
                    id: d.id,
                    revision: d.revision,
                    from: domain::now() - more * 86_400,
                });
            }
            a.y += 10.;
        }
        let close = middle(a, r, "Close", ButtonStyle::Ghost);
        self.foot(
            a,
            r,
            bottom,
            d,
            "A channel, a teammate or a ticket could help…",
        );
        close.then_some(Leave::Finish)
    }

    /// What was saved, with a way to each workstream.
    fn saved(&mut self, a: &mut Page, r: Rect, d: &Discovery) {
        let t = a.t;
        let mut parts = saved(&d.done.unwrap_or_default());
        let title = parts.remove(0);
        blank(a, r, &title, &parts.join("  ·  "));
        let width = a.w.min(420.);
        let area = Rect::from_min_max(
            pos2(r.center().x - width / 2., a.y),
            pos2(r.center().x + width / 2., r.bottom() - 20.),
        );
        let mut list =
            a.ui.new_child(UiBuilder::new().max_rect(area).id_salt("saved"));
        list.set_clip_rect(area);
        let mut seen = BTreeSet::new();
        ScrollArea::vertical().show(&mut list, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            for draft in &d.drafts {
                let Goal::Stream(id) = draft.goal else {
                    continue;
                };
                if !seen.insert(id) {
                    continue;
                }
                let (_, r) = ui.allocate_space(vec2(width, 46.));
                if t.hit(ui, r.shrink2(vec2(0., 1.)), &format!("saved-{id}")) {
                    self.v.go(Chat(id));
                }
                let (p, cy) = (ui.painter(), r.center().y);
                sprite(p, id as usize, pos2(r.left() + 22., cy), 1.9, t.dark);
                let title = visible(p, name(self.s, id), false);
                fit(p, r.left() + 46., cy, &title, width - 86., 15., "M", t.text);
                icon(p, Icon::Arrow, pos2(r.right() - 16., cy), 16., t.subtle);
            }
        });
    }

    /// The drafts, and below them the talk about them and what can be done with them.
    fn drafts(&mut self, a: &mut Page, r: Rect, d: &Discovery) -> Option<Leave> {
        let (t, s, p) = (a.t, self.s, a.ui.painter().clone());
        let searching = d.stage == Stage::Searching;
        let plan = Plan::of(d);
        // From the bottom up, because the list takes what is left.
        let actions = r.bottom() - 24. - BTN_LG;
        let steps = plan.steps(s).join("   ·   ");
        let steps = visible(&p, &steps, false);
        let steps = paragraph(&p, &steps, a.w, 14., t.muted);
        let steps_top = match plan.is_mixed() {
            true => actions - 12. - steps.size().y,
            false => actions,
        };
        let top = self.head(a, r, d);
        let foot = self.foot_height(a, d);
        let foot_bottom = steps_top - 14.;
        let list = Rect::from_min_max(
            pos2(r.left(), top),
            pos2(r.right(), (foot_bottom - foot).max(top + 1.)),
        );
        self.list(a, list, d);
        self.foot(a, r, foot_bottom, d, "Tell me what you’d like to change…");

        if plan.is_mixed() {
            p.galley(pos2(a.x, steps_top), steps, t.muted);
        }
        a.y = actions;
        // What the search itself has put there isn't an edit to take back.
        let last = d.undo.last();
        if last.is_some_and(|edit| !edit.order.is_empty() || !edit.rules.is_empty())
            && t.ghost_button(a.ui, a.x + 8., a.y, BTN_LG, "Undo last change", None)
        {
            self.act(a.ui, d, Act::Undo);
        }
        let name = plan.button();
        let width = a.action_width(&name, None);
        let style = match primary(!searching && !self.v.shape.rule_unsaved(d)) {
            _ if plan.is_empty() => ButtonStyle::Secondary,
            // A lookup that waits is what the page asks about first.
            ButtonStyle::Primary if waits(s, d) => ButtonStyle::Secondary,
            style => style,
        };
        let button = rect(a.end() - width, a.y, width, BTN_LG);
        // The same button all the time, whatever it says.
        let scoped =
            a.ui.new_child(UiBuilder::new().max_rect(button).id_salt("confirm"));
        if t.button(&scoped, button, &name, None, style) {
            if plan.is_empty() {
                return Some(Leave::Finish);
            }
            if let Some(rename) = self.v.shape.unsaved(d) {
                self.edit(a.ui, d, rename);
            }
            self.act(a.ui, d, Act::Confirm);
        }
        None
    }

    /// What was found, in a line, and what the search couldn't see. Returns where the list starts.
    fn head(&mut self, a: &mut Page, r: Rect, d: &Discovery) -> f32 {
        let (t, p) = (a.t, a.ui.painter().clone());
        a.y = r.top() + 26.;
        let title = match (&d.purpose, d.drafts.len()) {
            (_, 0) => "No workstreams left".into(),
            (Purpose::Work, n) => format!("I found {}", number(n, "possible workstream")),
            _ => format!("I found {}", number(related(d).0, "related event")),
        };
        sorting_hat(&p, pos2(a.x + 17., a.y + 13.), 2.3, t.dark);
        fit(
            &p,
            a.x + 46.,
            a.y + 15.,
            &title,
            a.w - 46.,
            20.,
            "B",
            t.text,
        );
        a.y += 42.;
        left_out(a, d, false);
        let new = self.arrived(d);
        if new > 0 && d.stage != Stage::Searching {
            let text = format!("{} arrived", number(new, "new event"));
            let w = label(&p, a.x, a.y + 8., &text, 14., "R", t.muted);
            let name = "Include them";
            let right = a.x + w + 16. + measure(&p, name, 13., "M");
            if link(a.ui, t, right, a.y + 8., name, "widen", t.orange).0 {
                (self.send)(Command::WidenReview {
                    id: d.id,
                    revision: d.revision,
                    from: d.from,
                });
            }
            a.y += 26.;
        }
        a.y + 2.
    }

    /// How many events came since the search began that it would have looked at.
    fn arrived(&self, d: &Discovery) -> usize {
        if d.purpose != Purpose::Work {
            return 0;
        }
        let events = &self.s.events;
        let first = events.partition_point(|e| e.id <= d.through);
        let its = |e: &&Event| {
            // What the review has looked up itself is in it already.
            d.looks_at(e.connection) && d.from <= e.data.at && !d.covers(e) && !event::gone(e)
        };
        events[first..].iter().filter(its).count()
    }

    /// The workstream that a page belongs to, or that of the Sorting Hat. A review of related
    /// events belongs to the chat that shows it.
    pub(super) fn stream_of(&self, screen: Screen) -> Option<Id> {
        let Drafts(id) = screen else {
            return screen.thread();
        };
        match self.s.discovery(id)?.purpose {
            Purpose::Work => None,
            Purpose::Related(stream) => Some(stream.unwrap_or(0)),
        }
    }
}
