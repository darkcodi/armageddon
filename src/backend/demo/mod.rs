//! Synchronous, in-memory backend. Reuse command validation and result handling,
//! without starting the persistent coordinator or any of its workers.
use super::agents;
use crate::domain::*;

mod connections;
mod fixtures;
mod imports;
mod past;
mod sdk;
mod search;

pub(crate) struct Demo {
    state: Box<State>,
    searches: search::Searches,
}

impl Demo {
    pub fn new() -> Result<Self, &'static str> {
        Ok(Self {
            state: Box::new(fixtures::seed(now())?),
            searches: Default::default(),
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn submit(&mut self, cmd: Command) {
        // Commands can fail after modifying several records. Publish only a
        // complete transaction, just as the persistent coordinator does.
        let mut next = self.state.clone();
        match next.command(cmd) {
            Ok(()) => {
                if next.reviews_affected(&self.state) {
                    next.refresh_reviews();
                }
                next.refresh_deadline();
                self.state = next;
                self.tick(now());
            }
            Err(e) => self.state.notice = e,
        }
    }

    pub fn tick(&mut self, at: Time) {
        let s = &mut self.state;
        connections::scan(s, at);
        imports::tick(s, at);
        s.flush_logs(at);
        if !s.sorting
            && s.sort_at.is_some_and(|due| due <= at)
            && let Err(e) = s.begin_sort()
        {
            s.notice = e;
        }
        // The turns of reviews are up to `searches`.
        let queued = |t: &&Task| t.status == "Queued" && t.review.is_none();
        while let Some(t) = s.tasks.iter().find(queued) {
            let t = t.clone();
            let turn = simulate(s, &t);
            s.complete(t.id, Ok(turn));
            s.refresh_deadline();
        }
        self.searches.advance(s, at);
        while let Some(p) = s.proposals.iter().find(|p| p.status == Status::Sending) {
            s.dispatched(p.id, Ok("Simulated in demo mode. Nothing was sent.".into()));
        }
    }
}

fn simulate(s: &State, t: &Task) -> agents::Turn {
    let mut output = AgentOutput::default();
    match t.role.as_str() {
        "Sort" => {
            for e in t.events.iter().filter_map(|&id| s.event(id)) {
                let destination = match e.data.title.as_str() {
                    "Maya Chen in #payments" => Some(fixtures::CHECKOUT),
                    "Sam Patel on !284" => Some(fixtures::HOOKS),
                    _ => s
                        .batches
                        .iter()
                        .flat_map(|b| &b.decisions)
                        .find(|r| r.event == e.id)
                        .and_then(|r| r.links.first().copied()),
                };
                let stream = destination
                    .and_then(|id| s.stream(id))
                    .filter(|w| !w.archived);
                output.routing.push(Routing {
                    event: e.id,
                    event_revision: e.revision,
                    links: stream.map(|w| w.id).into_iter().collect(),
                    reason: stream.map_or_else(
                        || "No matching active workstream.".into(),
                        |w| format!("This matches {}.", w.name),
                    ),
                    ..Default::default()
                });
            }
        }
        "Hat" => {
            output.text = format!(
                "There are {} events waiting to sort. You can review past decisions in the batches above.",
                s.events.iter().filter(|e| e.pending).count()
            )
        }
        _ => {
            output.text = if let Some(e) = t.events.first().and_then(|&id| s.event(id)) {
                if e.data.title.starts_with("API-829") {
                    "I linked the Sentry errors and started checking which invoice templates use the missing font.".into()
                } else {
                    format!(
                        "I reviewed “{}” in this demo. {}",
                        e.data.title, e.data.body
                    )
                }
            } else {
                "I’ve recorded your message for this demo session. No external agents or tools were used.".into()
            };
        }
    }
    agents::Turn {
        output,
        patch: None,
        allowed: Default::default(),
    }
}

#[cfg(test)]
mod tests;
