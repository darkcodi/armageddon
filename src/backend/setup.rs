//! The setup: which page can follow which, what became of its connections and drafts, and how its
//! end lets the Sorting Hat begin. It keeps no secret and connects nothing by itself.
use super::*;
use crate::{
    discovery::{Stage, Totals},
    history::Lookback,
    setup::{Move, Readiness, Setup, Step, USUAL, confirmed},
};

const ELSEWHERE: &str = "This isn't possible at this step of the setup.";

impl State {
    pub(super) fn move_setup(&mut self, m: Move) -> Result<(), String> {
        match (self.setup.step, m) {
            // A second click on the way out.
            (Step::Closed, Move::Skip | Move::Enter) => Ok(()),
            (Step::Closed, Move::Open) => self.open_setup(),
            (_, Move::Open) => Err("The setup is already open.".into()),
            (Step::Closed, _) => Err("The setup is closed.".into()),
            // Everything is saved by then, so both only leave the page.
            (Step::Finished, Move::Skip | Move::Enter) => {
                self.setup = Setup::default();
                Ok(())
            }
            (Step::Finished, _) => Err("The setup is done.".into()),
            (_, Move::Enter) => Err("Finish or skip the setup first.".into()),
            (_, Move::Skip) => {
                self.end_setup(None);
                Ok(())
            }
            (_, Move::To(to)) => self.go_to(to),
            (_, Move::Back) => self.go_back(),
            (Step::Tools, Move::Choose(tools)) => self.choose_tools(&tools),
            (Step::Connect, Move::Pass) => {
                if let Some(tool) = self.setup.tool()
                    && !self.setup.skipped.contains(&tool)
                {
                    self.setup.skipped.push(tool);
                }
                self.next_tool();
                Ok(())
            }
            (Step::Connect, Move::Next) => {
                if let Some(tool) = self.setup.tool() {
                    let c = self.setup.connection(tool);
                    let c = c.and_then(|id| self.connection(id));
                    let name = tool.name();
                    match c {
                        None => return Err(format!("Connect {name} first, or skip it.")),
                        Some(c) if !confirmed(c) => {
                            return Err(format!(
                                "{name} hasn't connected yet. Check its settings, or skip it."
                            ));
                        }
                        Some(_) => self.setup.skipped.retain(|s| *s != tool),
                    }
                }
                self.next_tool();
                Ok(())
            }
            (Step::Discover, Move::Options { without, back }) => {
                if back.from(crate::domain::now()).is_none() {
                    return Err("Choose a date in the past.".into());
                }
                (self.setup.without, self.setup.back) = (without, back);
                Ok(())
            }
            (_, Move::Choose(_) | Move::Pass | Move::Next | Move::Options { .. }) => {
                Err(ELSEWHERE.into())
            }
        }
    }

    /// Again from Settings. Sorting, dates, permissions and workstreams stay as they are.
    fn open_setup(&mut self) -> Result<(), String> {
        if self.demo {
            return Err("The demo has no setup.".into());
        }
        self.setup = Setup {
            step: Step::Tools,
            back: USUAL,
            ..Default::default()
        };
        self.follow_setup();
        let mut tools = Source::BUILT_INS.to_vec();
        tools.retain(|s| self.setup.connection(*s).is_some());
        self.setup.tools = tools;
        Ok(())
    }

    fn go_to(&mut self, to: Step) -> Result<(), String> {
        let first = self.setup.holding;
        match (self.setup.step, to) {
            // A second click.
            (from, to) if from == to => {}
            (Step::Welcome | Step::Connect | Step::Discover, Step::Tools) => {
                self.setup.step = Step::Tools;
            }
            (Step::Tools, Step::Welcome) if first => self.setup.step = Step::Welcome,
            (Step::Tools | Step::Discover, Step::Connect) => {
                let last = self.setup.tools.len().checked_sub(1);
                let last = last.ok_or("Choose a service first.")?;
                self.setup.at = self.unfinished().unwrap_or(last);
                self.setup.step = Step::Connect;
            }
            (Step::Tools | Step::Connect, Step::Discover) => {
                if let Some(tool) = self.unfinished().and_then(|at| self.setup.tools.get(at)) {
                    return Err(format!("Connect {} first, or skip it.", tool.name()));
                }
                if self.setup.tools.is_empty() {
                    self.any_bridge()?;
                }
                self.open_discover();
            }
            (Step::Discover, Step::Review) => {
                self.setup.review.ok_or("There is nothing to review yet.")?;
                self.setup.step = Step::Review;
            }
            (Step::Review, Step::Discover) => self.open_discover(),
            _ => return Err(ELSEWHERE.into()),
        }
        Ok(())
    }

    fn go_back(&mut self) -> Result<(), String> {
        let last = self.setup.tools.len().checked_sub(1);
        match (self.setup.step, last) {
            (Step::Tools, _) if self.setup.holding => self.setup.step = Step::Welcome,
            (Step::Connect, _) if self.setup.at > 0 => self.setup.at -= 1,
            (Step::Connect, _) | (Step::Discover, None) => self.setup.step = Step::Tools,
            (Step::Discover, Some(last)) => {
                self.setup.at = last;
                self.setup.step = Step::Connect;
            }
            // The drafts stay for whoever comes back to them.
            (Step::Review, _) => self.open_discover(),
            _ => return Err("This is the first step.".into()),
        }
        Ok(())
    }

    fn choose_tools(&mut self, tools: &[Source]) -> Result<(), String> {
        let mut chosen = Source::BUILT_INS.to_vec();
        chosen.retain(|s| tools.contains(s));
        if chosen.is_empty() {
            self.any_bridge()?;
        }
        self.setup.tools = chosen;
        // Choosing a service again is a reason to ask for it again.
        self.setup.skipped.clear();
        if let Some(at) = self.unfinished() {
            self.setup.at = at;
            self.setup.step = Step::Connect;
        } else {
            self.open_discover();
        }
        Ok(())
    }

    fn any_bridge(&self) -> Result<(), String> {
        let any = self.connections.iter().any(|c| c.enabled);
        any.then_some(())
            .ok_or_else(|| "Choose a service, or skip the setup and connect one later.".into())
    }

    /// The first chosen service that is neither connected nor skipped.
    fn unfinished(&self) -> Option<usize> {
        self.setup.tools.iter().position(|tool| {
            let c = self.setup.connection(*tool);
            let c = c.and_then(|id| self.connection(id));
            !self.setup.skipped.contains(tool) && !c.is_some_and(confirmed)
        })
    }

    fn next_tool(&mut self) {
        if self.setup.at + 1 < self.setup.tools.len() {
            self.setup.at += 1;
        } else {
            self.open_discover();
        }
    }

    fn open_discover(&mut self) {
        self.setup.step = Step::Discover;
        // The person may have signed in since the last time.
        self.ask_agent();
    }

    /// A search for the person's work that began in the setup is reviewed there. Its drafts go
    /// when the setup is skipped, and confirming them ends it. An earlier search makes way.
    pub(super) fn setup_review(&mut self, id: Id) {
        if !matches!(self.setup.step, Step::Discover | Step::Review) {
            return;
        }
        if let Some(old) = self.setup.review.replace(id).filter(|old| *old != id) {
            // One that is gone needs no closing.
            let _ = self.close_review(old);
        }
        self.setup.step = Step::Review;
    }

    /// Keeps the setup in line with its connections and its review, whoever has changed them.
    pub(super) fn follow_setup(&mut self) {
        if !self.setup.open() {
            return;
        }
        let mut connected: Vec<(Source, Id)> = vec![];
        for c in self.connections.iter().filter(|c| c.wire.is_some()) {
            let Some(source) = c.builtin() else { continue };
            match connected.iter_mut().find(|(s, _)| *s == source) {
                // A paused one of the same service can be left from another account.
                Some(known) if c.enabled => known.1 = c.id,
                Some(_) => {}
                None => connected.push((source, c.id)),
            }
        }
        self.setup.connected = connected;
        let mut without = std::mem::take(&mut self.setup.without);
        without.retain(|id| self.connection(*id).is_some());
        self.setup.without = without;

        let review = self.setup.review.and_then(|id| self.discovery(id));
        match review.map(|r| (&r.stage, r.done)) {
            Some((Stage::Confirmed, done)) => self.end_setup(Some(done.unwrap_or_default())),
            None | Some((Stage::Closed, _)) => {
                self.setup.review = None;
                if self.setup.step == Step::Review {
                    self.open_discover();
                }
            }
            Some(_) => {}
        }
    }

    /// Ends the setup: with what a confirmation has saved, or without saving the drafts. Whatever
    /// arrived in the meantime and still waits is sorted from here on, under the guidelines that
    /// are saved by now. Doing it again changes nothing.
    pub(super) fn end_setup(&mut self, totals: Option<Totals>) {
        if !self.setup.open() {
            return;
        }
        let held = std::mem::take(&mut self.setup.holding);
        if totals.is_some() {
            self.setup.step = Step::Finished;
            self.setup.totals = totals;
        } else {
            let review = self.setup.review;
            self.setup = Setup::default();
            if let Some(id) = review {
                let _ = self.close_review(id);
            }
        }
        if held {
            self.refresh_deadline();
        }
    }

    /// After a restart. Someone who saw the last page, or none, gets the regular app.
    pub(super) fn resume_setup(&mut self) {
        if !self.setup.open() {
            self.setup = Setup::default();
            return;
        }
        self.follow_setup();
        if self.setup.step == Step::Discover {
            self.ask_agent();
        }
    }

    /// Has the coordinator look whether Claude Code can be used.
    pub(super) fn ask_agent(&mut self) {
        self.readiness = if self.demo {
            Readiness::Ready
        } else {
            Readiness::Checking
        };
    }
}

impl Engine {
    /// Connects a built-in bridge. In the setup, one that was made for this service before, and
    /// that maybe couldn't sign in, takes the new settings instead of getting a twin.
    pub(super) fn connect(
        &mut self,
        source: Source,
        name: String,
        previous: Option<(Id, u64)>,
        mut settings: armageddon_proto::SettingsPut,
        history: Lookback,
    ) {
        let setup = &self.state.setup;
        let saved = setup.connection(source);
        let saved = saved.filter(|_| setup.open() && previous.is_none());
        let Some(c) = saved.and_then(|id| self.state.connection(id)) else {
            let root = self.protocol.root.clone();
            self.change(|s| s.connect_builtin(&root, source, name, previous, settings, history));
            return;
        };
        let (id, revision) = (c.id, c.revision);
        let wire = c.wire.as_ref().filter(|w| w.online);
        let Some(now) = wire.and_then(|w| w.settings.as_ref()) else {
            let why = if c.status == OTHER_ACCOUNT {
                "This is a different account. Disconnect the first one to use it."
            } else if !c.enabled {
                "This bridge is paused. Resume it in Settings."
            } else {
                "This bridge is still starting. Try again in a moment."
            };
            self.change(|_| Err(why.into()));
            return;
        };
        settings.base_revision = now.revision.clone();
        // Before the first sign-in the choice is only noted. After that it can reach further back.
        let known = c.history.sort_from.is_some();
        let new = if known {
            Lookback::Now
        } else {
            c.history.wanted
        };
        if history != new
            && !self.change(|s| {
                let mut all = s.connections.iter_mut();
                let c = all.find(|c| c.id == id).ok_or("Connection removed")?;
                if known {
                    // One that can't import still takes its settings.
                    let _ = c.import(history, crate::domain::now());
                } else {
                    c.history.wanted = history;
                }
                Ok(())
            })
        {
            return;
        }
        self.configure(id, revision, settings);
    }

    pub(super) fn check_agent(&mut self) {
        if self.state.readiness != Readiness::Checking || self.check.is_some() {
            return;
        }
        let (closing, tx) = (self.closing.clone(), self.out.clone());
        self.check = Some(thread::spawn(move || {
            let _ = tx.send(Update::Agent(claude::ready(&closing)));
        }));
    }

    pub(super) fn agent_checked(&mut self, found: Readiness) {
        if let Some(check) = self.check.take() {
            let _ = check.join();
        }
        // It isn't stored, so there is nothing to commit.
        let mut next = (*self.state).clone();
        next.readiness = found;
        self.publish(next);
    }
}

#[cfg(test)]
mod tests;
