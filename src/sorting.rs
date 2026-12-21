use super::*;
use events::Incoming;
pub(crate) mod schedule;
use schedule::{LIMIT, Pending};
use std::time::Duration;

fn sample_time(time: &str) -> f64 {
    let (hour, minute) = time.split_once(':').unwrap();
    hour.parse::<f64>().unwrap() * 3600. + minute.parse::<f64>().unwrap() * 60.
}

fn now(ui: &Ui) -> f64 {
    sample_time("09:46") + ui.input(|i| i.time)
}

// Keep the decision made at sort time, even if the user subsequently changes
// the links or reviews a proposal.
#[derive(Clone, Copy)]
enum Outcome {
    Linked(usize),
    Proposed(usize),
    Duplicate,
    Skipped(&'static str),
    Manual,
    Waiting,
}

#[derive(Default)]
struct Batch {
    time: f64,
    rows: Vec<(usize, Outcome)>,
    open: bool,
    manual: Vec<usize>,
    messages: Vec<String>,
}

impl Batch {
    fn summary(&self) -> String {
        let count = self.rows.len();
        let links = self
            .rows
            .iter()
            .filter(|(_, o)| matches!(o, Outcome::Linked(_)))
            .count();
        let proposals = self
            .rows
            .iter()
            .filter(|(_, o)| matches!(o, Outcome::Proposed(_)))
            .count();
        let mut summary = format!("{links} linked");
        if proposals != 0 {
            summary.push_str(&format!("   ·   {proposals} proposed"));
        }
        if count > links + proposals {
            summary.push_str(&format!("   ·   {} skipped", count - links - proposals));
        }
        summary
    }
}

#[derive(Default)]
pub struct SortingHat {
    pub draft: String,
    batches: Vec<Batch>,
    next: Vec<Pending>,
}

impl SortingHat {
    pub fn queue(&mut self, id: usize, target: usize, arrived: &str, fast_lane: bool) {
        self.next.push(Pending {
            id,
            target,
            arrived: sample_time(arrived),
            fast_lane,
        });
    }

    pub fn waiting(&self, id: usize) -> bool {
        self.next.iter().any(|e| e.id == id)
    }

    pub fn mark_manual(&mut self, id: usize) {
        // A manual assignment settles a waiting event without running the
        // Hat or starting a new cooldown. A later unlink stays unlinked.
        if let Some(index) = self.next.iter().position(|e| e.id == id) {
            self.next.remove(index);
            self.batches.last_mut().unwrap().manual.push(id);
        }
    }

    fn deadline(&self) -> Option<f64> {
        schedule::deadline(&self.next, self.batches.last().map(|batch| batch.time))
    }

    pub fn send(&mut self, text: String) {
        self.batches.last_mut().unwrap().messages.push(text);
    }

    pub fn seed_batches(&mut self, events: &[Incoming], offset: usize) {
        // Sample run times include each historical SDK wake. Events are stored
        // newest first, but a conversation reads oldest first.
        let mut rows = events.iter().enumerate().rev().peekable();
        for time in [
            "07:50", "08:02", "08:16", "08:18", "08:27", "08:31", "08:37", "08:51", "09:06",
            "09:20", "09:33", "09:38", "09:40", "09:44",
        ] {
            let mut batch = Batch {
                time: sample_time(time),
                ..Default::default()
            };
            while let Some((index, event)) = rows.next_if(|(_, event)| event.raw.1 <= time) {
                let outcome = if let Some(&stream) = event.links.first() {
                    Outcome::Linked(stream)
                } else if let Some(i) = event.suggestion {
                    Outcome::Proposed(i)
                } else if event.raw.2.starts_with("PAY-421") {
                    Outcome::Duplicate
                } else {
                    Outcome::Skipped("I skipped this successful pipeline run.")
                };
                batch.rows.push((index + offset, outcome));
            }
            self.batches.push(batch);
        }
        self.batches.last_mut().unwrap().open = true;
    }
}

impl Model {
    pub fn tick_sorting(&mut self, ui: &Ui) {
        let now = now(ui);
        if self.hat.deadline().is_some_and(|due| now >= due) {
            self.sort_next(now);
        }
        if let Some(due) = self.hat.deadline() {
            let remaining = due - now;
            let delay = if self.screen == Screen::SortingHat {
                // Repaint when the displayed second changes, even while idle.
                remaining - (remaining.ceil() - 1.)
            } else {
                remaining
            };
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(delay.max(0.)));
        }
    }

    pub fn sort_next(&mut self, now: f64) {
        if self.hat.next.is_empty() {
            return;
        }
        let mut rows = vec![];
        let count = self.hat.next.len().min(LIMIT);
        let batch: Vec<_> = self.hat.next.drain(..count).collect();
        for Pending { id, target, .. } in batch {
            self.relink(id, None, Some(target));
            let outcome = if self.events[id].links.contains(&target) {
                Outcome::Linked(target)
            } else {
                Outcome::Skipped("The destination is archived.")
            };
            rows.push((id, outcome));
        }
        self.hat.batches.push(Batch {
            time: now,
            rows,
            open: true,
            ..Default::default()
        });
        if self.screen == Screen::SortingHat {
            self.jumped = true;
        }
    }

    pub fn sorting_status(&self, p: &Painter, t: &Theme, w: f32) {
        let count: usize = self
            .hat
            .batches
            .iter()
            .map(|b| b.rows.len() + b.manual.len())
            .sum();
        let waiting = self.hat.next.len();
        icon(p, "check", pos2(w - 248., 34.), 16., t.green);
        label(
            p,
            w - 232.,
            34.,
            &format!("{count} processed"),
            14.,
            "M",
            t.ink,
        );
        icon(
            p,
            "clock",
            pos2(w - 118., 34.),
            16.,
            if waiting > 0 { t.orange } else { t.muted },
        );
        label(
            p,
            w - 102.,
            34.,
            &format!("{waiting} waiting"),
            14.,
            "M",
            t.ink,
        );
    }

    pub fn sorting_thread(&mut self, ui: &Ui, t: &Theme, x: f32, mut y: f32, w: f32) -> f32 {
        let p = ui.painter();
        y += 28.;
        let left = x + 45.;
        let width = w - 45.;
        for index in 0..self.hat.batches.len() {
            let batch = &self.hat.batches[index];
            let open = batch.open;
            let count = batch.rows.len();
            let minute = batch.time as u64 / 60;
            let time = format!("{:02}:{:02}", minute / 60 % 24, minute % 60);
            if open {
                y += 13.;
                sorting_hat(p, pos2(x + 15., y + 14.), 2.25, t.dark);
                label(p, left, y + 14., "The Sorting Hat", 16., "B", t.text);
                label(p, left + 138., y + 14., &time, 13., "R", t.subtle);
                y += 38.;
                if batch
                    .rows
                    .iter()
                    .any(|(_, o)| matches!(o, Outcome::Proposed(_)))
                {
                    y = para(
                        p,
                        left,
                        y,
                        width,
                        "The invoice errors don’t match an existing workstream, so I proposed a new one.",
                        16.,
                        t.text,
                    ) + 13.;
                }
            } else {
                icon(p, "check", pos2(x + 15., y + 22.), 16., t.green);
            }
            let header = rect(left, y, width, 44.);
            let clicked = t.hit(ui, header.shrink(2.), &format!("sort-{index}"));
            let cy = header.center().y;
            icon(
                p,
                if open { "down" } else { "arrow" },
                pos2(left + 14., cy),
                16.,
                t.muted,
            );
            let a = label(
                p,
                left + 30.,
                cy,
                &format!("Batch {}", index + 1),
                15.,
                "M",
                t.text,
            );
            let noun = if count == 1 { "event" } else { "events" };
            label(
                p,
                left + 44. + a,
                cy,
                &format!("{count} {noun}"),
                14.,
                "R",
                t.muted,
            );
            right(
                p,
                x + w - 10.,
                cy,
                if open { "Processed" } else { &time },
                13.,
                if open { t.green } else { t.subtle },
            );
            if open {
                icon(p, "check", pos2(x + w - 87., cy), 15., t.green);
            }
            fit(
                p,
                left + 188.,
                cy,
                &batch.summary(),
                width - 293.,
                14.,
                "R",
                t.muted,
            );
            if clicked {
                self.hat.batches[index].open = !open;
            }
            y += 44.;
            if open {
                for slot in 0..count {
                    let (id, outcome) = self.hat.batches[index].rows[slot];
                    y = self.sorting_row(ui, t, left + 10., y, width - 20., id, outcome);
                }
                y += 5.;
                p.rect_stroke(header.with_max_y(y), 13, (1., t.line), StrokeKind::Inside);
                y += 17.;
            } else {
                t.rule(p, left, y, width);
                y += 4.;
            }
            if !self.hat.batches[index].manual.is_empty() {
                label(p, left, y + 20., "Sorted manually", 15., "M", t.ink);
                y += 40.;
                for slot in 0..self.hat.batches[index].manual.len() {
                    let id = self.hat.batches[index].manual[slot];
                    y = self.sorting_row(ui, t, left + 10., y, width - 20., id, Outcome::Manual);
                }
                y += 12.;
            }
            if index + 1 == self.hat.batches.len() && !self.hat.next.is_empty() {
                y = self.waiting_rows(ui, t, left, y, width);
            }
            let messages = &self.hat.batches[index].messages;
            y = self.user_messages(p, t, x, y, w, messages);
        }
        y
    }

    fn waiting_rows(&mut self, ui: &Ui, t: &Theme, left: f32, mut y: f32, width: f32) -> f32 {
        let p = ui.painter();
        let cy = y + 21.;
        icon(p, "clock", pos2(left - 30., cy), 21., t.orange);
        let a = label(p, left, cy, "Next batch", 16., "B", t.text);
        if let Some(deadline) = self.hat.deadline() {
            let secs = (deadline - now(ui)).ceil() as u64;
            let timer = format!("Sorting in {}:{:02}", secs / 60, secs % 60);
            let x = left + a + 16.;
            let size = label(p, x, cy, &timer, 14., "M", t.muted);
            ui.interact(rect(x,cy-15.,size,30.), ui.scope_id().with("sort-timer"), Sense::hover())
                .on_hover_text("I wait 20 seconds from the first event and 5 minutes between batches. Direct messages, mentions and assignments shorten the cooldown to 30 seconds. A full batch of 25 can run once the cooldown ends.");
        }
        let sort = t.button(
            ui,
            rect(left + width - 98., y + 4., 98., 34.),
            "Sort now",
            "",
            "outline",
        );
        y += 48.;
        for i in 0..self.hat.next.len().min(LIMIT) {
            let id = self.hat.next[i].id;
            y = self.sorting_row(ui, t, left + 10., y, width - 20., id, Outcome::Waiting);
        }
        if sort {
            self.sort_next(now(ui));
        }
        y
    }

    fn sorting_row(
        &mut self,
        ui: &Ui,
        t: &Theme,
        x: f32,
        y: f32,
        w: f32,
        id: usize,
        outcome: Outcome,
    ) -> f32 {
        let p = ui.painter();
        let event = &self.events[id];
        let raw = &event.raw;
        let end = x + w;
        let target = end - 220.;
        let compact = ui.clip_rect().height() < 500.;
        let min_height: f32 = if compact { 36. } else { 40. };
        let height = min_height.max(32. * event.links.len() as f32 + 4.);
        let cy = y + height / 2.;
        t.rule(p, x, y, w);
        let clicked = t.hit(
            ui,
            rect(x, y + 2., target - x - 16., height - 4.),
            &format!("sort-event-{id}"),
        );
        if clicked {
            self.expanded = (self.expanded != Some(id)).then_some(id);
        }
        let open = self.expanded == Some(id);
        icon(
            p,
            if open { "down" } else { "arrow" },
            pos2(x + 13., cy),
            13.,
            t.subtle,
        );
        label(p, x + 29., cy, raw.1, 13., "R", t.subtle);
        icon(p, raw.0, pos2(x + 88., cy), 17., t.text);
        fit(p, x + 109., cy, raw.2, target - x - 133., 14., "R", t.ink);
        let mut destination = None;
        let mut proposal = None;
        if !event.links.is_empty() {
            icon(p, "to", pos2(target - 15., cy), 16., t.subtle);
            for (slot, &stream) in event.links.iter().enumerate() {
                let at = cy + (slot as f32 - (event.links.len() - 1) as f32 / 2.) * 32.;
                if t.hit(
                    ui,
                    rect(target, at - 15., 220., 30.),
                    &format!("destination-{id}-{stream}"),
                ) {
                    destination = Some(stream);
                }
                sprite(p, stream, pos2(target + 15., at), 1.45, t.dark);
                fit(
                    p,
                    target + 33.,
                    at,
                    &self.streams[stream].name,
                    181.,
                    14.,
                    "M",
                    t.ink,
                );
            }
        } else if let Outcome::Proposed(i) = outcome
            && self.proposals[i].decision == Decision::Pending
        {
            if t.hit(
                ui,
                rect(target, cy - 15., 220., 30.),
                &format!("suggest-{id}"),
            ) {
                proposal = Some(i);
            }
            icon(p, "plus", pos2(target + 15., cy), 16., t.orange);
            fit(
                p,
                target + 33.,
                cy,
                &self.proposals[i].draft,
                183.,
                14.,
                "M",
                t.orange,
            );
        } else {
            let state = match outcome {
                Outcome::Waiting => "Waiting to sort",
                Outcome::Duplicate => "Duplicate",
                Outcome::Skipped(_) => "Skipped",
                Outcome::Proposed(i) if self.proposals[i].decision == Decision::Rejected => {
                    "Proposal rejected"
                }
                Outcome::Manual => "Manually unlinked",
                _ => "Unlinked",
            };
            label(p, target + 7., cy, state, 14., "R", t.muted);
        }
        let mut bottom = y + height;
        if open {
            if measure(p, raw.2, 14., "R") > target - x - 133. {
                bottom = para(p, x + 29., bottom, w - 44., raw.2, 14., t.text) + 4.;
            }
            bottom = para(p, x + 29., bottom, w - 44., raw.3, 14., t.ink) + 4.;
            let detail = match outcome {
                Outcome::Linked(i) => format!("I linked this to {}.", self.streams[i].name),
                Outcome::Proposed(_) => {
                    "I proposed a new workstream for these invoice errors.".into()
                }
                Outcome::Duplicate => "I skipped this repeat of the PAY-421 alert.".into(),
                Outcome::Skipped(reason) => reason.into(),
                Outcome::Manual => "You handled this event in Events.".into(),
                Outcome::Waiting => "I haven’t processed this event yet.".into(),
            };
            bottom = para(p, x + 29., bottom, w - 44., &detail, 14., t.muted) + 12.;
            if clicked {
                ui.scroll_to_rect(rect(x, y, w, bottom - y), None);
            }
        }
        if let Some(i) = destination {
            self.open(i);
        } else if let Some(i) = proposal {
            self.go(Screen::Review(i));
        }
        bottom
    }
}
