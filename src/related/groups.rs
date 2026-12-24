//! The person's own work, as candidate projects.
use super::{
    Limits,
    clue::{each_word, is_common, stem},
    find::{date, wrote},
    graph::{Clock, Graph, N, What, own_title, person, title, v1},
    summary::{Counts, counts},
};
use crate::{
    discovery::{Activity, Reason},
    domain::{Event, Id, Time},
};
use armageddon_proto::text::cleaned;
use serde_json::Value;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
};

const DAY: Time = 86_400;
/// Without any activity for so long, open work is left lying.
const IDLE: Time = 21 * DAY;
/// Talk without anything to show for it is alive for so long.
const FRESH: Time = 7 * DAY;
/// Fewer messages than these are a chat and no project.
const TALK: usize = 4;
/// A ticket with more parts than these can be the work of many people.
const PARTS: usize = 5;
/// The most events that only words and people add to a group.
const GUESSES: usize = 5;

/// A candidate project.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// Of its main ticket, or else its main merge request, alert or thread, as the provider has it.
    pub title: String,
    /// By time, the sure ones first.
    pub events: Vec<Reason>,
    /// Of the sure events.
    pub counts: Counts,
    /// When the first and the last sure event was.
    pub first: Time,
    pub last: Time,
    pub activity: Activity,
    /// What the estimate rests on, such as "!118 is still open".
    pub why: String,
    /// Its tickets, merge requests and alerts, in the bridges' own form, the main ones first.
    /// Those that are only named come last: nothing of them is stored.
    pub refs: Vec<String>,
    /// The workstreams that have some of these events now, and how many, most first.
    pub streams: Vec<(Id, usize)>,
    /// How many of its events a limit left out.
    pub left_out: usize,
}

/// What discovery found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    /// Ongoing ones first, then uncertain, inactive and completed ones, each the latest first.
    pub groups: Vec<Group>,
    /// Events of the person's own that belong to no group, by time.
    pub loose: Vec<Id>,
    /// What was left out because of a limit, in plain words. Empty when nothing was.
    pub cut: Vec<String>,
}

/// Which items are one project.
struct Parts {
    up: Vec<N>,
    /// Whether the project has a ticket. Two projects with a ticket each stay two.
    ticket: Vec<bool>,
    /// Threads about more than two projects. They are in one of them, without being sure.
    vague: BTreeSet<N>,
}
impl Parts {
    fn of(&self, mut n: N) -> N {
        while self.up[n] != n {
            n = self.up[n];
        }
        n
    }
    fn join(&mut self, a: N, b: N) {
        let tops = [self.of(a), self.of(b)];
        let top = tops[0].min(tops[1]);
        self.ticket[top] = tops.iter().any(|n| self.ticket[*n]);
        for mut n in [a, b] {
            // Everything on the way gets a short one, also in long chains.
            while self.up[n] != n {
                n = std::mem::replace(&mut self.up[n], top);
            }
            self.up[n] = top;
        }
    }
    fn both(&self, a: N, b: N) -> bool {
        self.ticket[self.of(a)] && self.ticket[self.of(b)]
    }
}

impl Parts {
    /// Joins items by what shows that they are the same work, the clearest first: the ticket that
    /// a merge request is for, then links between items, and then threads. Lists and hubs join
    /// nothing, and neither does a mention between the work for two tickets. Of a ticket with many
    /// parts, only those of the person are one project.
    fn new(g: &Graph, me: &Me) -> Self {
        let ticket = g.nodes.iter().map(|node| node.what == What::Ticket);
        let mut parts = Self {
            up: (0..g.nodes.len()).collect(),
            ticket: ticket.collect(),
            vague: BTreeSet::new(),
        };
        let plain = |n: N| !g.nodes[n].hub && !g.nodes[n].list;
        let mut children: HashMap<N, usize> = HashMap::new();
        for parent in g.nodes.iter().filter_map(|node| node.parent) {
            *children.entry(parent).or_default() += 1;
        }
        for (n, node) in g.nodes.iter().enumerate() {
            let own = node.tickets.iter().filter(|_| node.tickets.len() <= 3);
            let few = |parent: &&N| children[*parent] <= PARTS || me.owns(g, n);
            for ticket in own.chain(node.parent.iter().filter(few)) {
                if !g.nodes[*ticket].hub {
                    parts.join(n, *ticket);
                }
            }
        }
        let mut links = vec![];
        for (from, node) in g.nodes.iter().enumerate() {
            if !node.what.is_work() || !plain(from) {
                continue;
            }
            for link in &node.out {
                let to = &g.nodes[link.to];
                if to.what.is_work() && plain(link.to) {
                    let mutual = to.out.iter().any(|link| link.to == from);
                    links.push((!mutual, Reverse(link.count), from, link.to));
                }
            }
        }
        links.sort_unstable();
        for (one_way, _, from, to) in links {
            if !one_way || !parts.both(from, to) {
                parts.join(from, to);
            }
        }
        for (n, node) in g.nodes.iter().enumerate() {
            if matches!(node.what, What::Thread | What::Other) && plain(n) {
                parts.thread(g, n);
            }
        }
        for (n, node) in g.nodes.iter().enumerate() {
            let all = || node.out.iter().chain(&node.into);
            let to = match node.what {
                What::Thread => all().find(|link| {
                    let other = g.nodes[link.to].what == What::Thread;
                    other && plain(n) && plain(link.to) && !parts.both(n, link.to)
                }),
                What::Build => {
                    let change = |link: &&_| {
                        let link: &super::graph::Link = link;
                        g.nodes[link.to].what == What::Change
                    };
                    all().find(change)
                }
                What::Log => all().find(|link| plain(link.to)),
                _ => None,
            };
            if let Some(to) = to.map(|link| link.to) {
                parts.join(n, to);
            }
        }
        parts
    }

    /// A thread belongs to what it names most. It makes one project of several only when these
    /// have at most one ticket and the same people, and with a ticket one message has to be about
    /// all of them. "Please review !93 and !94" is about two, and so is any longer list.
    fn thread(&mut self, g: &Graph, n: N) {
        let node = &g.nodes[n];
        let mut near: BTreeMap<N, (usize, usize)> = BTreeMap::new();
        let mut crews = vec![];
        for link in node.out.iter().chain(&node.into) {
            let to = &g.nodes[link.to];
            if to.what.is_work() && !to.hub && !to.list {
                let part = near.entry(self.of(link.to)).or_insert((0, link.by));
                *part = (part.0 + link.count, part.1.min(link.by));
                crews.push(crew(g, link.to));
            }
        }
        let mut near: Vec<_> = near.into_iter().collect();
        near.sort_by_key(|(part, (count, by))| (!self.ticket[*part], Reverse(*count), *by));
        let near: Vec<N> = near.into_iter().map(|(part, _)| part).collect();
        let Some(best) = near.first().copied() else {
            return;
        };
        let tickets = near.iter().filter(|part| self.ticket[**part]).count();
        let together = node.events.iter().any(|row| {
            let names = &g.rows[*row].names;
            let has = |part: &N| names.iter().any(|n| self.of(*n) == *part);
            names.len() <= 4 && near.iter().all(has)
        });
        crews.retain(|crew| !crew.is_empty());
        let few = crews.len() <= 2;
        let known = crews.pop().unwrap_or_default();
        let same = known.is_empty()
            || known
                .iter()
                .any(|one| crews.iter().all(|crew| crew.contains(one)));
        self.join(n, best);
        if same && (tickets == 0 && few || tickets == 1 && together) {
            near.iter().for_each(|part| self.join(best, *part));
        } else if near.len() > 2 {
            self.vague.insert(n);
        }
    }
}
/// Whose merge requests an item is about.
fn crew<'a>(g: &Graph<'a>, n: N) -> BTreeSet<&'a str> {
    let node = &g.nodes[n];
    let links = node.out.iter().chain(&node.into).map(|link| link.to);
    let near = links.filter(|_| node.what == What::Ticket);
    let near = near.chain([n]).filter(|n| g.nodes[*n].what == What::Change);
    let last = near.filter_map(|n| g.nodes[n].events.last());
    let author = last.map(|row| &v1(g.rows[*row].e)["fields"]["author"]);
    author.filter_map(Value::as_str).collect()
}

/// How the person takes part in something, as far as events tell.
struct Me<'a> {
    names: HashMap<Id, BTreeSet<&'a str>>,
}
impl<'a> Me<'a> {
    fn new(g: &Graph<'a>) -> Self {
        let mut names: HashMap<Id, BTreeSet<&'a str>> = HashMap::new();
        for row in &g.rows {
            let v = v1(row.e);
            let before = v["context"].as_array().into_iter().flatten();
            let actors = before.map(|item| &item["actor"]).chain([&v["actor"]]);
            for actor in actors.filter(|actor| actor["is_me"] == true) {
                let known = [&actor["id"], &actor["name"]].into_iter();
                let known = known.filter_map(Value::as_str).filter(|s| !s.is_empty());
                names.entry(row.e.connection).or_default().extend(known);
            }
        }
        Self { names }
    }
    fn is(&self, e: &Event, v: &Value) -> bool {
        let names = self.names.get(&e.connection);
        names
            .zip(v.as_str())
            .is_some_and(|(names, name)| names.contains(name))
    }
    /// How much an event has to do with the person, up to 3, and why.
    fn part(&self, e: &Event) -> Option<(u8, &'static str)> {
        let v = v1(e);
        let fields = &v["fields"];
        let kind = v["kind"].as_str().unwrap_or_default();
        if v["actor"]["is_me"] == true {
            return Some(match kind {
                "change.opened" => (3, "You opened it"),
                "change.merged" => (3, "You merged it"),
                "change.approved" => (3, "You approved it"),
                "ticket.created" => (3, "You created it"),
                "change.commented" | "ticket.commented" | "ticket.mentioned" => {
                    (3, "You wrote this")
                }
                kind if kind.starts_with("message.") => (3, "You wrote this"),
                _ => (3, "You did this"),
            });
        }
        // Jira only sends assignments that involve the person. Sentry sends them all.
        let assigned = ["assignee", "assignee_id"].map(|key| self.is(e, &fields[key]));
        let to_me = assigned.contains(&true)
            || !self.names.contains_key(&e.connection)
                && fields["previous_assignee"].is_null()
                && fields["assignee_id"].is_null();
        match kind {
            "change.review_requested" => Some((2, "You were asked to review it")),
            "ticket.assigned" if to_me => Some((2, "Assigned to you")),
            _ if v["mentions_me"] == true => Some((2, "Mentions you")),
            "message.dm" => Some((1, "Sent to you")),
            "message.thread_reply" => Some((1, "In a thread that you are in")),
            _ => None,
        }
    }
    /// Whether an item is the person's to do: their merge request, review or ticket.
    fn owns(&self, g: &Graph, n: N) -> bool {
        g.nodes[n].events.last().is_some_and(|row| {
            let e = g.rows[*row].e;
            let fields = &v1(e)["fields"];
            let one = ["author", "author_id", "assignee", "assignee_id"];
            let reviewers = fields["reviewers"].as_array().into_iter().flatten();
            let mut people = one.iter().map(|key| &fields[*key]).chain(reviewers);
            people.any(|name| self.is(e, name))
        })
    }
}

/// Groups the person's own work into candidate projects. It starts from what they did, own,
/// review, are assigned to or are mentioned in, and takes in what is linked to it, whoever did
/// that and on whatever bridge.
///
/// Every event is in one group at most. Which bridges and which period count is for the caller to
/// choose. `limits.stream` has no meaning here.
pub fn groups<'a>(events: impl IntoIterator<Item = &'a Event>, now: Time, limits: &Limits) -> Work {
    let clock = Clock::new(limits);
    let limits = &Limits {
        stream: None,
        ..limits.clone()
    };
    let g = Graph::new(events, limits, &clock);
    let me = Me::new(&g);
    let parts = Parts::new(&g, &me);
    let mut members: BTreeMap<N, Vec<N>> = BTreeMap::new();
    for n in 0..g.nodes.len() {
        members.entry(parts.of(n)).or_default().push(n);
    }
    let mut work = Work::default();
    let mut projects = vec![];
    let mut rest = vec![];
    for nodes in members.into_values() {
        let rows = nodes.iter().flat_map(|n| &g.nodes[*n].events);
        let part = |row: &usize| me.part(g.rows[*row].e).map_or(0, |(part, _)| part);
        let (mut own, mut best, mut talk) = (vec![], 0, 0);
        for row in rows {
            let part = part(row);
            if parts.vague.contains(&g.rows[*row].node) {
                // Unless it is a guess of some group in the end.
                work.loose.extend((part >= 2).then_some(g.rows[*row].e.id));
                continue;
            }
            best = best.max(part);
            talk += usize::from(g.nodes[g.rows[*row].node].what == What::Thread);
            if part >= 2 {
                own.push(g.rows[*row].e.id);
            }
        }
        let real = |n: &&N| g.nodes[**n].what.is_work() && !g.nodes[**n].events.is_empty();
        let is_work = nodes.iter().any(|n| real(&n));
        let mine = best >= 1 || nodes.iter().filter(real).any(|n| me.owns(&g, *n));
        if is_work && mine || talk >= TALK && best == 3 {
            projects.push(Project::new(&g, &me, nodes, &parts.vague));
        } else {
            work.loose.extend(own);
            rest.extend(nodes);
        }
    }
    guess(&g, &me, &mut projects, &rest, now);
    let mut guessed = BTreeSet::new();
    for project in projects {
        guessed.extend(project.guesses.iter().map(|(event, _)| *event));
        work.groups.push(project.group(&g, &me, now, limits));
    }
    work.loose.retain(|id| !guessed.contains(id));
    let at: HashMap<Id, usize> = (g.rows.iter().enumerate())
        .map(|(i, row)| (row.e.id, i))
        .collect();
    work.loose.sort_unstable_by_key(|id| at.get(id).copied());
    let order = |group: &Group| (group.activity, Reverse(group.last));
    work.groups
        .sort_by(|a, b| (order(a), &a.refs).cmp(&(order(b), &b.refs)));
    if work.groups.len() > limits.groups {
        let more = work.groups.len() - limits.groups;
        work.groups.truncate(limits.groups);
        work.cut.push(format!("{more} more groups were left out."));
    }
    let left: usize = work.groups.iter().map(|group| group.left_out).sum();
    if left > 0 {
        work.cut
            .push(format!("{left} more events of these groups were left out."));
    }
    if clock.was_late() {
        work.cut
            .push("The search took too long and ended early.".into());
    }
    work
}

struct Project {
    /// The main items first.
    nodes: Vec<N>,
    title: String,
    /// The sure events, by time.
    rows: Vec<usize>,
    guesses: Vec<(Id, String)>,
}
impl Project {
    fn new(g: &Graph, me: &Me, mut nodes: Vec<N>, vague: &BTreeSet<N>) -> Self {
        let inside: BTreeSet<N> = nodes.iter().copied().collect();
        let near = |n: N| {
            let node = &g.nodes[n];
            let links = node.into.iter().chain(&node.out);
            links.filter(|link| inside.contains(&link.to)).count()
        };
        nodes.sort_by_cached_key(|n| {
            let node = &g.nodes[*n];
            let children = |link: &&super::graph::Link| g.nodes[link.to].parent == Some(*n);
            let whole = node.into.iter().any(|link| children(&link));
            let stored = !node.events.is_empty();
            let own = me.owns(g, *n);
            let size = (Reverse(near(*n)), Reverse(node.events.len()));
            (!stored, node.what, !whole, !own, size, node.name.clone())
        });
        let rows = nodes.iter().flat_map(|n| &g.nodes[*n].events).copied();
        let mut rows: Vec<_> = rows.collect();
        rows.sort_unstable();
        let mut guesses = vec![];
        rows.retain(|row| {
            let node = g.rows[*row].node;
            let why = g.mention(*row, |n| inside.contains(&n) && n != node);
            let is_vague = vague.contains(&node);
            if let Some(why) = why.filter(|_| is_vague && guesses.len() < GUESSES) {
                guesses.push((g.rows[*row].e.id, why));
            }
            !is_vague
        });
        let main = nodes.first().filter(|n| !g.nodes[**n].events.is_empty());
        // The newest event has the title that the item has now.
        let row = main.and_then(|n| match g.nodes[*n].what {
            What::Thread => Some(g.main(*n)),
            _ => g.nodes[*n].events.last().copied(),
        });
        let title = row.map(|row| title(g.rows[row].e)).unwrap_or_default();
        Self {
            nodes,
            title,
            rows,
            guesses,
        }
    }
    fn times(&self, g: &Graph) -> Vec<Time> {
        self.rows.iter().map(|row| g.rows[*row].e.data.at).collect()
    }

    fn group(self, g: &Graph, me: &Me, now: Time, limits: &Limits) -> Group {
        let inside: BTreeSet<N> = self.nodes.iter().copied().collect();
        let (activity, why) = activity(g, &self.nodes, &self.rows, now);
        let all = || self.rows.iter().map(|row| g.rows[*row].e);
        let mut streams: BTreeMap<Id, usize> = BTreeMap::new();
        for stream in all().flat_map(|e| &e.links) {
            *streams.entry(*stream).or_default() += 1;
        }
        let mut streams: Vec<_> = streams.into_iter().collect();
        streams.sort_by_key(|(stream, count)| (Reverse(*count), *stream));
        let at = |row: Option<&usize>| row.map_or(0, |row| g.rows[*row].e.data.at);
        let (first, last) = (at(self.rows.first()), at(self.rows.last()));
        let counts = counts(all());

        let mut rows = self.rows;
        let left_out = rows.len().saturating_sub(limits.events);
        if left_out > 0 {
            // How each item began and what the person did, and then the latest.
            rows.sort_by_cached_key(|row| {
                let part = me.part(g.rows[*row].e).map_or(0, |(part, _)| part);
                let main = g.main(g.rows[*row].node) == *row;
                (!main, Reverse(part), Reverse(*row))
            });
            rows.truncate(limits.events);
            rows.sort_unstable();
        }
        let why_here = |row: usize| {
            let node = g.rows[row].node;
            let part = me.part(g.rows[row].e).filter(|(part, _)| *part >= 2);
            if let Some((_, why)) = part {
                return why.into();
            }
            if let Some(why) = g.mention(row, |n| inside.contains(&n) && n != node) {
                return why;
            }
            let mut links = g.nodes[node].into.iter();
            match links.find(|link| inside.contains(&link.to)) {
                Some(link) if g.main(node) == row => format!("Linked from {}", g.label(link.to)),
                _ => g.nodes[node].what.same().into(),
            }
        };
        let sure = rows.iter().map(|row| Reason {
            event: g.rows[*row].e.id,
            why: why_here(*row),
            sure: true,
        });
        let mut events: Vec<_> = sure.collect();
        events.extend(self.guesses.into_iter().map(|(event, why)| Reason {
            event,
            why,
            sure: false,
        }));
        let work = self.nodes.iter().map(|n| &g.nodes[*n]);
        let refs = work.filter(|node| node.what.is_work());
        Group {
            title: self.title,
            events,
            counts,
            first,
            last,
            activity,
            why,
            refs: refs.map(|node| node.name.to_string()).collect(),
            streams,
            left_out,
        }
    }
}

/// Adds threads and alerts that no project has, but whose words, people and time fit one. That is
/// only possible, for the person to look at.
fn guess(g: &Graph, me: &Me, projects: &mut [Project], rest: &[N], now: Time) {
    let mut words: HashMap<String, Vec<(usize, String)>> = HashMap::new();
    let mut people: Vec<BTreeSet<(Id, &str)>> = vec![];
    for (i, project) in projects.iter().enumerate() {
        let mut titles = BTreeSet::new();
        let work = project.nodes.iter().filter(|n| g.nodes[**n].what.is_work());
        for row in work.filter_map(|n| g.nodes[*n].events.last()).take(8) {
            titles.insert(title(g.rows[*row].e));
        }
        for title in titles {
            each_word(&title, &mut |word| {
                let small = word.to_lowercase();
                let digits = small.bytes().all(|b| b.is_ascii_digit());
                if digits || small.chars().count() < 4 || is_common(&small) {
                    return;
                }
                let of = words.entry(stem(word)).or_default();
                if of.iter().all(|(project, _)| *project != i) {
                    of.push((i, small));
                }
            });
        }
        let rows = project.rows.iter();
        people.push(rows.filter_map(|row| person(g.rows[*row].e)).collect());
    }
    // How many projects and loose items have a word tells whether it says anything.
    let mut fits: Vec<(N, BTreeSet<String>)> = vec![];
    let mut spread: HashMap<String, usize> = HashMap::new();
    for n in rest {
        let node = &g.nodes[*n];
        if !matches!(node.what, What::Thread | What::Alert) || node.events.is_empty() || node.list {
            continue;
        }
        let mut has = BTreeSet::new();
        for row in node.events.iter().take(50) {
            let e = g.rows[*row].e;
            let title = v1(e)["subject_title"].as_str().unwrap_or_default();
            for text in [own_title(title, v1(e)), &e.data.body] {
                let text = text.split_at(text.floor_char_boundary(2048)).0;
                each_word(text, &mut |word| {
                    let stem = stem(word);
                    if words.contains_key(&stem) {
                        has.insert(stem);
                    }
                });
            }
        }
        for word in &has {
            *spread.entry(word.clone()).or_default() += 1;
        }
        if has.len() >= 2 {
            fits.push((*n, has));
        }
    }
    let common = (rest.len() / 20).max(10);
    for (n, has) in fits {
        let mut shared: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for word in &has {
            let projects = words.get(word).map(Vec::as_slice).unwrap_or_default();
            let known = spread.get(word).copied().unwrap_or_default();
            if projects.len() <= 3 && known <= common {
                for (project, word) in projects {
                    shared.entry(*project).or_default().push(word);
                }
            }
        }
        let events = &g.nodes[n].events;
        let (Some(first), Some(last)) = (events.first(), events.last()) else {
            continue;
        };
        let (from, to) = (g.rows[*first].e.data.at, g.rows[*last].e.data.at);
        let who: BTreeSet<_> = events
            .iter()
            .filter_map(|row| person(g.rows[*row].e))
            .collect();
        let own = events.iter().any(|row| me.part(g.rows[*row].e).is_some());
        let near = |i: usize| {
            let rows = &projects[i].rows;
            let at = |row: Option<&usize>| row.map_or(0, |row| g.rows[*row].e.data.at);
            from <= at(rows.last()) + 14 * DAY && to >= at(rows.first()) - 14 * DAY
        };
        let known = |i: usize| own || !people[i].is_disjoint(&who);
        let best = shared
            .into_iter()
            .filter(|(i, words)| words.len() >= 2 && near(*i) && known(*i))
            .max_by_key(|(i, words)| (words.len(), Reverse(*i)));
        let Some((i, mut words)) = best else {
            continue;
        };
        words.truncate(3);
        let times = projects[i].times(g);
        let words = match words.split_last() {
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => continue,
        };
        for row in events.iter().take(3) {
            if projects[i].guesses.len() < GUESSES {
                let e = g.rows[*row].e;
                let why = if *row == events[0] {
                    wrote(e, &words, &times, now)
                } else {
                    g.nodes[n].what.same().into()
                };
                projects[i].guesses.push((e.id, why));
            }
        }
    }
}

/// How an item stands.
enum Stand {
    Open(String),
    Done(Time, String),
    /// The provider has a word for it that says nothing here.
    Unclear(String),
}

fn stand(g: &Graph, n: N, now: Time) -> Option<Stand> {
    let node = &g.nodes[n];
    let label = g.label(n);
    let events = || node.events.iter().rev().map(|row| g.rows[*row].e);
    let kind = |e: &Event, kind: &str| v1(e)["kind"] == kind;
    let on = |at: Time| date(at, now);
    match node.what {
        What::Change => {
            let state = |e: &Event, state: &str| v1(e)["fields"]["state"] == state;
            if let Some(e) = events().find(|e| kind(e, "change.merged")) {
                let text = format!("{label} was merged on {}", on(e.data.at));
                return Some(Stand::Done(e.data.at, text));
            }
            // Each event has the state that was known when it was read, so an old one can be out
            // of date. Nothing takes a merge back.
            let last = events().next()?;
            if events().any(|e| state(e, "merged")) {
                return Some(Stand::Done(last.data.at, format!("{label} was merged")));
            }
            let closed = events().find(|e| kind(e, "change.closed"));
            if let Some(e) = closed.filter(|e| e.id == last.id || !state(last, "opened")) {
                let text = format!("{label} was closed on {}", on(e.data.at));
                return Some(Stand::Done(e.data.at, text));
            }
            if state(last, "closed") {
                return Some(Stand::Done(last.data.at, format!("{label} was closed")));
            }
            state(last, "opened").then(|| {
                let draft = v1(last)["fields"]["draft"] == true;
                let how = if draft { "a draft" } else { "open" };
                Stand::Open(format!("{label} is still {how}"))
            })
        }
        What::Ticket => {
            let last = events().next()?;
            let status = v1(last)["fields"]["status"].as_str()?;
            let moved = events()
                .find(|e| kind(e, "ticket.transitioned") && v1(e)["fields"]["to_status"] == status);
            let small = status.trim().to_lowercase();
            let how = match small.as_str() {
                "done" | "resolved" | "fixed" | "complete" | "completed" | "released"
                | "shipped" | "verified" | "deployed" => "resolved",
                "closed" | "cancelled" | "canceled" | "rejected" | "declined" | "duplicate"
                | "abandoned" | "obsolete" | "won't do" | "won't fix" | "wontfix" => "closed",
                "in progress" | "in development" | "doing" | "started" => {
                    return Some(Stand::Open(format!("{label} is in progress")));
                }
                "in review" | "review" | "code review" | "in code review" => {
                    return Some(Stand::Open(format!("{label} is in review")));
                }
                "open"
                | "opened"
                | "reopened"
                | "new"
                | "to do"
                | "todo"
                | "backlog"
                | "ready"
                | "blocked"
                | "on hold"
                | "waiting"
                | "testing"
                | "in testing"
                | "qa"
                | "in qa"
                | "selected for development"
                | "triage" => {
                    return Some(Stand::Open(format!("{label} is still open")));
                }
                _ => {
                    let status = cleaned(status, 30);
                    return Some(Stand::Unclear(format!("{label} is “{status}”")));
                }
            };
            Some(match moved {
                Some(e) => {
                    let text = format!("{label} was {how} on {}", on(e.data.at));
                    Stand::Done(e.data.at, text)
                }
                None => Stand::Done(last.data.at, format!("{label} was {how}")),
            })
        }
        What::Alert => {
            let turn = events().find(|e| kind(e, "alert.fired") || kind(e, "alert.resolved"));
            let last = events().next()?;
            let status = v1(last)["fields"]["status"].as_str();
            match (turn, status) {
                (Some(e), _) if kind(e, "alert.resolved") => {
                    let text = format!("{label} was resolved on {}", on(e.data.at));
                    Some(Stand::Done(e.data.at, text))
                }
                (_, Some("resolved")) => {
                    Some(Stand::Done(last.data.at, format!("{label} was resolved")))
                }
                (_, Some("unresolved")) | (Some(_), None) => {
                    Some(Stand::Open(format!("{label} is still unresolved")))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether a project goes on, and what shows it. That it is old never means that it is done.
fn activity(g: &Graph, nodes: &[N], rows: &[usize], now: Time) -> (Activity, String) {
    let last = rows.last().map_or(0, |row| g.rows[*row].e.data.at);
    let quiet = now - last > IDLE;
    let (mut open, mut done, mut unclear) = (vec![], vec![], vec![]);
    for n in nodes {
        // Errors stay open for ever, so they only count when there is nothing else.
        let alert = g.nodes[*n].what == What::Alert;
        match stand(g, *n, now) {
            Some(Stand::Open(text)) => {
                let last = g.nodes[*n].events.last().copied();
                open.push((alert, g.nodes[*n].what != What::Change, Reverse(last), text));
            }
            Some(Stand::Done(at, text)) => done.push((alert, Reverse(at), text)),
            Some(Stand::Unclear(text)) => unclear.push(text),
            None => {}
        }
    }
    open.sort();
    done.sort();
    if done.iter().any(|(alert, ..)| !alert) {
        open.retain(|(alert, ..)| !alert);
    }
    let since = date(last, now);
    if let Some((.., text)) = open.into_iter().next() {
        return if quiet {
            let text = format!("{text}, but nothing has happened since {since}");
            (Activity::Inactive, text)
        } else {
            (Activity::Ongoing, text)
        };
    }
    if let Some(text) = unclear.into_iter().next() {
        return (Activity::Uncertain, text);
    }
    if let Some((_, Reverse(at), text)) = done.into_iter().next() {
        let after = rows.iter().filter(|row| {
            let e = g.rows[**row].e;
            let talk = !e.data.body.is_empty() && v1(e)["actor"]["is_bot"] != true;
            talk && e.data.at > at + 2 * DAY
        });
        return if !quiet && after.count() >= 2 {
            let text = format!("{text}, but people still write about it");
            (Activity::Uncertain, text)
        } else {
            (Activity::Completed, text)
        };
    }
    let recent = rows.iter().rev();
    let recent = recent.take_while(|row| now - g.rows[**row].e.data.at <= FRESH);
    match recent.count() {
        _ if quiet => {
            let text = format!("Nothing has happened since {since}");
            (Activity::Inactive, text)
        }
        n if n >= TALK => (Activity::Ongoing, format!("{n} events in the last week")),
        _ => (
            Activity::Uncertain,
            format!("Only talk, the last of it on {since}"),
        ),
    }
}
