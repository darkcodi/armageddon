//! For which commit or status a draft counts: the last one that its agent was told. A lookup's
//! answer, a refusal, or the event of a push or a move tells it. What the app knows beyond that
//! only decides whether the draft comes too late.
use super::*;
use armageddon_proto::text::cleaned;
use stale::{BASIS, COMMIT, Outdated, STATUS, decided, known, topic};

/// An item, by its connection and reference.
type About = (Id, String);
/// Since when something is so, what it is, and an event that says it.
type Known<'a> = (Id, &'a str, Option<Id>);

pub(super) const UNSEEN: &str = "No agent has looked at this commit.";
pub(super) const LOOK_AGAIN: &str = "Look at its current version, then propose this again.";

/// What an agent has seen of the changes that its draft is for.
pub(super) enum Unseen {
    /// Nothing yet.
    Yet,
    /// Only an earlier commit, or it has heard of a new one.
    New,
    /// Nothing, and no lookup can show it.
    Never,
}

/// What an agent was told, in all turns of its session.
#[derive(Default)]
struct Heard<'a> {
    own: Vec<&'a Told>,
    /// What the subagents of a Lead have looked at and reported on, as far as it never looked at
    /// that itself.
    looks: Vec<&'a Told>,
}

/// What is no longer as it was when a draft was made: its target, or something that it cites.
pub(super) fn changed(field: usize, value: &str, cites: bool) -> String {
    match (field, cites) {
        (COMMIT, false) => "The merge request has new commits.".into(),
        (COMMIT, true) => "A merge request it cites has new commits.".into(),
        (_, false) => format!("The status is now {}.", cleaned(value, 100)),
        (_, true) => format!("A ticket it cites is now {}.", cleaned(value, 100)),
    }
}

/// The state of an item, as a draft keeps it. It has both details, so that a later reading never
/// fills one in.
pub(super) fn state(of: impl Fn(usize) -> Option<String>) -> serde_json::Value {
    let both = [COMMIT, STATUS].map(|field| (BASIS[field].to_owned(), of(field).into()));
    serde_json::Value::Object(both.into_iter().collect())
}
/// The state that a draft is for: that of its target, or of an event that it cites.
fn drafted(p: &Proposal, event: Option<Id>, field: usize) -> Option<&str> {
    let basis = &p.payload["binding"]["basis"];
    let state = event.map_or(&basis["item"], |id| &basis[id.to_string()]);
    state[BASIS[field]].as_str()
}

/// What an event tells the agent that gets it.
pub(super) fn says(e: &Event) -> impl Iterator<Item = Told> {
    [COMMIT, STATUS].into_iter().filter_map(move |field| {
        let (at, value) = known(e, field, Id::MAX)?;
        Some(Told {
            about: topic(e),
            field,
            value: value.into(),
            at,
            way: if stale::is_news(e, field) {
                Way::News
            } else {
                Way::Along
            },
            event: Some(e.id),
        })
    })
}

/// What a list of events tells about each of its items.
pub(super) fn listed(events: &[&Event]) -> Vec<Told> {
    let mut told: Vec<Told> = vec![];
    for e in events {
        let about = topic(e);
        for field in [COMMIT, STATUS] {
            if told.iter().any(|t| t.field == field && t.about == about) {
                continue;
            }
            let same = events.iter().copied().filter(|o| topic(o) == about);
            told.extend(stale::newest(same, field).map(|(_, value, _)| Told {
                about: about.clone(),
                field,
                value: value.into(),
                way: Way::News,
                ..Default::default()
            }));
        }
    }
    told
}

/// Whether this is about the changes themselves.
fn on_changes(p: &Proposal) -> bool {
    let Change::Action(kind) = &p.change else {
        return false;
    };
    // The form in which a comment can name a line of the diff.
    let form = || serde_json::from_str::<serde_json::Value>(&p.body).unwrap_or_default();
    kind == "change.approve"
        || kind == "change.comment" && p.reply.is_none() && !form()["position"].is_null()
}

/// Who remembers what a turn was told: the Lead of a workstream or a subagent, in one session.
fn agent(t: &Task) -> Option<(Id, bool, Option<uuid::Uuid>)> {
    let (lead, session) = (t.role == "Lead", t.session.as_ref().map(|s| s.id));
    (lead || session.is_some()).then_some((t.stream, lead, session))
}

impl State {
    /// This turn and the others of its session.
    fn turns(&self, t: &Task) -> impl Iterator<Item = &Task> {
        let (id, own) = (t.id, agent(t));
        let turns = self.tasks.iter();
        turns.filter(move |o| o.id == id || own.is_some() && agent(o) == own)
    }
    /// All that this agent was told.
    fn told(&self, t: &Task) -> impl Iterator<Item = &Told> {
        self.turns(t).flat_map(|o| &o.told)
    }
    /// Notes what a turn tells its agent. An event counts as the agent has got it first: nobody
    /// points out what a scan has refreshed in it since.
    pub(super) fn tell(&mut self, turn: Id, told: impl IntoIterator<Item = Told>) {
        let Some(i) = self.tasks.iter().position(|t| t.id == turn) else {
            return;
        };
        let mut new: Vec<Told> = vec![];
        for t in told {
            let again =
                |o: &Told| *o == t || t.event.is_some() && (o.event, o.field) == (t.event, t.field);
            if !self.told(&self.tasks[i]).chain(&new).any(again) {
                new.push(t);
            }
        }
        if !new.is_empty() {
            self.tasks[i].told.extend(new);
        }
    }
    /// What a turn with this input tells its agent: the answer that it gets, why its drafts are
    /// outdated, and the events.
    pub(super) fn tells(&self, t: &Task, input: &AgentInput) -> Vec<Told> {
        let answer = self.proposals.iter().filter(|p| {
            let reply = p.payload["wire"]["reply"].as_u64();
            reply.is_some() && reply == t.bridge_reply
        });
        let told = answer.chain(&input.proposals).flat_map(|p| p.told.clone());
        told.chain(input.events.iter().flat_map(says)).collect()
    }

    /// What the agent of this draft was told.
    fn heard(&self, a: &Action) -> Heard<'_> {
        let Some(t) = self.tasks.iter().find(|t| Some(t.id) == a.aim.turn) else {
            return Heard::default();
        };
        let own: Vec<_> = self.told(t).collect();
        // The Lead gets the reports of its subagents in a turn of its own.
        let reports = self.turns(t).filter(|r| {
            r.role == "Lead" && r.id <= t.id && r.parent.is_some() && r.bridge_reply.is_none()
        });
        let reports: Vec<_> = reports.collect();
        let looks = self.tasks.iter().filter(|o| {
            let mut reports = reports.iter();
            o.role == "Subagent"
                && o.status == "Completed"
                && reports.any(|r| r.parent == o.parent && r.id > o.id)
        });
        let looks = looks.flat_map(|o| &o.told).filter(|l| {
            let seen = |t: &&Told| t.way == Way::Look && t.about == l.about;
            l.way == Way::Look && !own.iter().any(seen)
        });
        Heard {
            looks: looks.collect(),
            own,
        }
    }
    /// The last that an agent was told of an item. Without a look and any news, that is what came
    /// with the event that it answers.
    fn last<'a>(
        &self,
        heard: &Heard<'a>,
        about: &About,
        field: usize,
        answers: Option<Id>,
    ) -> Option<&'a Told> {
        let of = |t: &&Told| t.field == field && t.about == *about && !t.value.is_empty();
        let own = heard.own.iter().copied().filter(of);
        let (along, said): (Vec<_>, Vec<_>) = own.partition(|t| t.way == Way::Along);
        // An old push can arrive late.
        let push = |t: &&Told| stale::push(self.event(t.event?)?);
        let newest = said.iter().filter_map(push).max();
        let said = said.into_iter();
        let said = said.filter(|t| push(t).is_none_or(|n| Some(n) == newest));
        let own = said.max_by_key(|t| t.at).or_else(|| {
            let answered = along.iter().find(|t| t.event == answers);
            answered.or(along.iter().max_by_key(|t| t.at)).copied()
        });
        let looks = heard.looks.iter().copied().filter(of);
        own.into_iter().chain(looks).max_by_key(|t| t.at)
    }
    /// Whether an agent knows how an item is.
    pub(super) fn is_told(&self, a: &Action, about: &About, field: usize) -> bool {
        self.last(&self.heard(a), about, field, None).is_some()
    }

    /// What a draft is for: the state of its target and of everything that it cites, as its agent
    /// was told. What the agent only names, it never got, counts as it was when the turn began.
    pub(super) fn basis(&self, a: &Action, events: &[Id]) -> serde_json::Value {
        let (told, observed) = (self.heard(a), a.observed.unwrap_or(self.next));
        let mut all = serde_json::Map::new();
        let mut items: Vec<(About, serde_json::Value)> = vec![];
        if let Some(item) = &a.aim.item {
            let about = (item.connection, item.id.clone());
            let state = state(|field| Some(self.last(&told, &about, field, None)?.value.clone()));
            all.insert("item".into(), state.clone());
            items.push((about, state));
        }
        for e in events.iter().filter_map(|id| self.event(*id)) {
            let about = topic(e);
            // One item has one state, whichever of its events are given.
            let same = items.iter().find(|(of, _)| *of == about);
            let state = same.map(|(_, state)| state.clone()).unwrap_or_else(|| {
                state(|field| {
                    let told = self.last(&told, &about, field, Some(a.event));
                    let own = || known(e, field, observed).or(known(e, field, Id::MAX));
                    let value = told.map(|t| t.value.as_str()).or(own().map(|(_, v)| v));
                    value.map(Into::into)
                })
            });
            all.insert(e.id.to_string(), state.clone());
            items.push((about, state));
        }
        all.into()
    }

    /// The last commit or status of an item that the app has read anywhere.
    pub(super) fn current(&self, about: &About, field: usize) -> Option<Known<'_>> {
        let events = self.events.iter().filter(|e| stale::is_about(e, about));
        let seen = stale::newest(events, field);
        let told = self.proposals.iter().flat_map(|p| {
            // What has arrived while the bridge was at work can be newer than its answer.
            let asked = p.payload["wire"]["after"].as_u64().unwrap_or(Id::MAX);
            p.told.iter().map(move |t| (t.at.min(asked), t))
        });
        let told = told
            .filter(|(_, t)| t.field == field && t.about == *about && !t.value.is_empty())
            .max_by_key(|(at, t)| (*at, t.at));
        match (seen, told) {
            (Some((since, value, e)), Some((at, t))) if at >= since => {
                Some((at, &t.value, (t.value == value).then_some(e.id)))
            }
            (Some((since, value, e)), _) => Some((since, value, Some(e.id))),
            (None, told) => told.map(|(at, t)| (at, t.value.as_str(), None)),
        }
    }
    /// Whether an item still is as this lookup has shown it.
    pub(super) fn holds(&self, read: &Proposal) -> bool {
        let item = self.writes_to(read);
        let told = read.told.iter().filter(|t| Some(&t.about) == item.as_ref());
        let mut told = told.filter_map(|t| Some((&t.value, self.current(&t.about, t.field)?)));
        told.all(|(value, (_, now, _))| value.is_empty() || value == now)
    }
    /// The merge request that a draft writes to, and the commit that it is for.
    pub(super) fn commit<'a>(&self, p: &'a Proposal) -> Option<(About, &'a str)> {
        let Change::Action(kind) = &p.change else {
            return None;
        };
        let drafted = drafted(p, p.target_event(), COMMIT)?;
        let about = kind.starts_with("change.").then(|| self.writes_to(p))?;
        Some((about?, drafted))
    }
    /// A commit that is newer than the one a draft is for.
    pub(super) fn new_commit(&self, p: &Proposal) -> Option<Outdated> {
        let (about, drafted) = self.commit(p)?;
        let new = self.current(&about, COMMIT);
        let new = new.filter(|(_, value, _)| *value != drafted)?;
        Some(newer(about, COMMIT, new, false))
    }
    /// What is newer than the agent was told, of the target or of something that the draft cites.
    pub(super) fn behind(&self, p: &Proposal) -> Option<Outdated> {
        let Change::Action(kind) = &p.change else {
            return None;
        };
        let target = self.writes_to(p);
        let own = match kind.split_once('.') {
            Some(("change", _)) => Some(COMMIT),
            Some(("ticket", _)) => Some(STATUS),
            _ => None,
        };
        let own = target.clone().zip(own);
        let own = own.map(|(about, field)| (about, field, p.target_event(), false));
        let cited = p.events.iter().filter_map(|&id| self.event(id));
        let cited = cited.map(|e| (topic(e), e.id));
        let cited = cited.filter(|(about, _)| target.as_ref() != Some(about));
        let cited = cited.flat_map(|(about, id)| {
            [COMMIT, STATUS].map(|field| (about.clone(), field, Some(id), true))
        });
        own.into_iter()
            .chain(cited)
            .find_map(|(about, field, event, cites)| {
                let drafted = drafted(p, event, field)?;
                let new = self.current(&about, field);
                let new = new.filter(|(_, value, _)| *value != drafted)?;
                Some(newer(about, field, new, cites))
            })
    }

    /// Whether a draft is for changes that its agent hasn't looked at. An approval says that
    /// somebody has, and a comment on a line is for what is in it.
    pub(super) fn unseen(&self, p: &Proposal, a: &Action) -> Option<Unseen> {
        let c = self.connection(self.carrier(p)?)?;
        if !on_changes(p) || c.wire.is_none() {
            return None;
        }
        let about = self.writes_to(p)?;
        let told = self.heard(a);
        let looks = told.own.iter().chain(&told.looks);
        let looks = looks.filter(|t| t.way == Way::Look && t.about == about);
        let looks: Vec<_> = looks.collect();
        let commit = self.commit(p).map(|(_, commit)| commit);
        let of_commit = |t: &&&&Told| t.field == COMMIT && !t.value.is_empty();
        let mut commits = looks.iter().filter(of_commit).peekable();
        let before = commits.peek().is_some();
        if commits.any(|t| Some(t.value.as_str()) == commit) {
            return None;
        }
        // A bridge that names no commit in its answers can't show this one either.
        let shows = |kind: &str| Self::withheld(c, &Change::Read(kind.into())).is_none();
        if !looks.is_empty() && !before || !shows("object") && !shows("change.diff") {
            return Some(Unseen::Never);
        }
        // It has heard of a push, or a refusal has told it.
        let last = self.last(&told, &about, COMMIT, None);
        let new = last.is_some_and(|t| match t.way {
            Way::News => t.event.is_some(),
            way => way == Way::Refusal,
        });
        Some(if before || new {
            Unseen::New
        } else {
            Unseen::Yet
        })
    }

    /// Why an agent can't draft this. It is told by that what is new, so that its next draft is
    /// for that.
    pub(super) fn refuse(&mut self, turn: Id, p: &Proposal, a: &Action) -> Option<String> {
        const AGAIN: &str = "Look at the changes again, then propose this again.";
        if let Some(new) = self.behind(p) {
            let on_target = |t: &Told| self.writes_to(p).as_ref() == Some(&t.about);
            let changes = new
                .told
                .as_ref()
                .is_some_and(|t| t.field == COMMIT && on_target(t));
            let (at, way) = (self.id(), Way::Refusal);
            self.tell(turn, new.told.map(|told| Told { at, way, ..told }));
            let again = if changes { AGAIN } else { LOOK_AGAIN };
            return Some(format!("{} {again}", new.why));
        }
        match self.unseen(p, a)? {
            Unseen::Yet => Some("Look at the changes first, then propose this again.".into()),
            Unseen::New => Some(format!("{} {AGAIN}", changed(COMMIT, "", false))),
            Unseen::Never => None,
        }
    }

    /// Whether an agent knows only from a refusal what this is for. That stood in for an outdated
    /// draft, and what replaces one waits until the person has decided about it.
    pub(super) fn only_refused(&self, p: &Proposal, a: &Action) -> bool {
        let told = self.heard(a);
        let elsewhere = |t: &Told| {
            let mut all = told.own.iter().chain(&told.looks);
            all.any(|o| {
                matches!(o.way, Way::Look | Way::News)
                    && (&o.about, o.field, &o.value) == (&t.about, t.field, &t.value)
            })
        };
        let events = p.events.iter().filter_map(|&id| self.event(id));
        let mut items = self.writes_to(p).into_iter().chain(events.map(topic));
        let settled = |since: Id| {
            let later = |q: &&Proposal| q.stream == p.stream && q.id > since && decided(q);
            let mut later = self.proposals.iter().filter(later);
            later.any(|q| self.same_topic(q, p))
        };
        items.any(|about| {
            let last = [COMMIT, STATUS].map(|field| self.last(&told, &about, field, None));
            let mut last = last.into_iter().flatten();
            last.any(|t| t.way == Way::Refusal && !elsewhere(t) && !settled(t.at))
        })
    }
}

/// Why a draft is outdated, and what the next one has to be for.
pub(super) fn newer(about: About, field: usize, new: Known, cites: bool) -> Outdated {
    let (at, value, event) = new;
    Outdated {
        event,
        why: changed(field, value, cites),
        told: Some(Told {
            about,
            field,
            value: value.into(),
            at,
            way: Way::News,
            event: None,
        }),
    }
}

/// What a lookup or a refusal says about an item, if it can be true.
pub(super) fn learned(about: About, field: usize, value: &str, way: Way) -> Option<Told> {
    let fits = if way == Way::Look {
        value.len() <= armageddon_proto::limits::MAX_FIELD_STRING_BYTES
    } else if field == COMMIT {
        matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        !value.is_empty() && cleaned(value, 100) == value
    };
    fits.then(|| Told {
        about,
        field,
        value: value.into(),
        way,
        ..Default::default()
    })
}
