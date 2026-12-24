//! Stored events by the item that they belong to, and what these items name. It is made once for
//! a search, so that following a reference is a lookup.
use super::{Limits, refs};
use crate::{
    domain::{Event, Id},
    event::{self, line},
    splunk,
};
use armageddon_proto::text::cleaned;
use serde_json::Value;
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    time::Instant,
};

/// The place of an item in [`Graph::nodes`].
pub(super) type N = usize;
/// How much of one text is read.
const READ: usize = 16 * 1024;
/// An item that names more kinds of work than this is a list, such as release notes.
const LIST: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum What {
    Ticket,
    Change,
    Alert,
    Thread,
    Other,
    /// A pipeline or a deployment.
    Build,
    /// One line of a log.
    Log,
}
impl What {
    fn of_name(name: &str) -> Option<Self> {
        Some(match refs::split(name) {
            ("sentry", "issue", _) | ("splunk", "search" | "fired" | "query", _) => Self::Alert,
            ("splunk", "event", _) => Self::Log,
            (_, "mr" | "pr", _) => Self::Change,
            ("jira" | "gitlab" | "github", "issue", _) => Self::Ticket,
            (_, "msg", _) => Self::Thread,
            (_, "pipeline", _) => Self::Build,
            _ => return None,
        })
    }
    pub fn of(e: &Event) -> Self {
        let v = &e.data.target["v1"];
        if splunk::is_log(e) {
            return Self::Log;
        }
        let known = v["subject"].as_str().and_then(Self::of_name);
        let kind = v["kind"].as_str().unwrap_or_default();
        known.unwrap_or_else(|| match kind.split('.').next() {
            Some("message") => Self::Thread,
            Some("ticket") => Self::Ticket,
            Some("change") => Self::Change,
            Some("alert" | "query") => Self::Alert,
            Some("pipeline" | "deploy") => Self::Build,
            _ => Self::Other,
        })
    }
    /// How others of the same item are called.
    pub fn same(self) -> &'static str {
        match self {
            Self::Ticket => "Same issue",
            Self::Change => "Same merge request",
            Self::Alert => "Same alert",
            Self::Thread => "Same thread",
            Self::Build => "Same pipeline",
            Self::Other | Self::Log => "Same item",
        }
    }
    /// Whether a person can work on it, apart from talking.
    pub fn is_work(self) -> bool {
        matches!(self, Self::Ticket | Self::Change | Self::Alert)
    }
}

/// That an item names another one, or is named by it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Link {
    pub to: N,
    /// The first event that says so, and how many do.
    pub by: usize,
    pub count: usize,
}

/// An item: a ticket, a merge request, a thread… Others can name one that isn't stored.
#[derive(Debug)]
pub(super) struct Node<'a> {
    pub name: Cow<'a, str>,
    pub what: What,
    /// By time.
    pub events: Vec<usize>,
    /// What its events name.
    pub out: Vec<Link>,
    /// Whose events name it.
    pub into: Vec<Link>,
    pub parent: Option<N>,
    /// The tickets in the title of a merge request, or else in its branch.
    pub tickets: Vec<N>,
    /// So much else names it that this says nothing.
    pub hub: bool,
    /// It names so much that this says nothing.
    pub list: bool,
    /// The person took it out of this workstream.
    pub refused: bool,
}

pub(super) struct Row<'a> {
    pub e: &'a Event,
    pub node: N,
    pub names: Vec<N>,
}

/// Ends work that takes too long.
pub(super) struct Clock {
    until: Option<Instant>,
    over: Cell<bool>,
}
impl Clock {
    pub fn new(limits: &Limits) -> Self {
        Self {
            until: Instant::now().checked_add(limits.time),
            over: Cell::new(false),
        }
    }
    pub fn late(&self) -> bool {
        if self.until.is_some_and(|until| Instant::now() >= until) {
            self.over.set(true);
        }
        self.over.get()
    }
    pub fn was_late(&self) -> bool {
        self.over.get()
    }
}

pub(super) struct Graph<'a> {
    /// By time.
    pub rows: Vec<Row<'a>>,
    pub nodes: Vec<Node<'a>>,
    names: HashMap<Cow<'a, str>, N>,
    /// Where the GitLab bridges read. A link elsewhere isn't to one of their merge requests.
    hosts: BTreeSet<String>,
    edges: HashMap<(N, N), usize>,
}

pub(super) fn v1(e: &Event) -> &Value {
    &e.data.target["v1"]
}
fn string(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| (1..=512).contains(&s.len()))
}
fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(string)
}

/// The item that an event belongs to. Lines of a log and events of a channel are their own.
pub(super) fn item(e: &Event) -> Cow<'_, str> {
    let v = v1(e);
    let subject = string(&v["subject"]).filter(|s| !refs::is_place(s));
    let subject = subject.filter(|_| !splunk::is_log(e));
    let name = subject.or_else(|| string(&v["id"])).map(refs::item);
    name.unwrap_or_else(|| Cow::Owned(format!("event:{}:{}", e.connection, e.data.key)))
}

/// `acme.com` of `gitlab.acme.com`: a service can have more names in one place.
fn domain(host: &str) -> String {
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    let mut parts: Vec<_> = host.rsplit('.').take(2).collect();
    parts.reverse();
    parts.join(".")
}

impl<'a> Graph<'a> {
    pub fn new(
        events: impl IntoIterator<Item = &'a Event>,
        limits: &Limits,
        clock: &Clock,
    ) -> Self {
        let mut live = vec![];
        let (mut refused, mut kept) = (HashSet::new(), HashSet::new());
        // Texts that don't count, although later events of the thread repeat them.
        let mut dropped: HashSet<&'a str> = HashSet::new();
        for e in events {
            if event::gone(e) {
                dropped.extend(string(&v1(e)["id"]));
                continue;
            }
            if let Some(stream) = limits.stream {
                if e.links.contains(&stream) {
                    kept.insert(item(e));
                } else if e.removed_links.contains(&stream) {
                    refused.insert(item(e));
                    dropped.extend(string(&v1(e)["id"]));
                    continue;
                }
            }
            live.push(e);
        }
        live.sort_by_key(|e| (e.data.at, e.id));
        live.dedup_by_key(|e| e.id);
        let mut graph = Self {
            rows: Vec::with_capacity(live.len()),
            nodes: vec![],
            names: HashMap::with_capacity(live.len()),
            hosts: BTreeSet::new(),
            edges: HashMap::new(),
        };
        for e in live {
            let name = item(e);
            let node = match graph.names.get(&name) {
                Some(node) => *node,
                None => graph.add(name, What::of(e)),
            };
            graph.nodes[node].events.push(graph.rows.len());
            let names = vec![];
            graph.rows.push(Row { e, node, names });
        }
        graph.other_names();
        for name in refused.difference(&kept) {
            if let Some(node) = graph.names.get(name) {
                graph.nodes[*node].refused = true;
            } else if let Some(what) = What::of_name(name) {
                let node = graph.add(name.clone(), what);
                graph.nodes[node].refused = true;
            }
        }
        graph.read(dropped, clock);
        graph.titles();
        graph.weigh(limits.hub);
        graph
    }

    fn add(&mut self, name: Cow<'a, str>, what: What) -> N {
        let node = self.nodes.len();
        self.names.insert(name.clone(), node);
        self.nodes.push(Node {
            name,
            what,
            events: vec![],
            out: vec![],
            into: vec![],
            parent: None,
            tickets: vec![],
            hub: false,
            list: false,
            refused: false,
        });
        node
    }

    /// Replies, comments and addresses lead to their item, also those that only a later event of
    /// the same thread has.
    fn other_names(&mut self) {
        for row in &self.rows {
            let v = v1(row.e);
            let mut also = |name: Cow<'a, str>| {
                self.names.entry(name).or_insert(row.node);
            };
            string(&v["id"]).into_iter().for_each(|id| also(id.into()));
            if row.e.data.url.starts_with("https://") {
                let name = refs::address(&row.e.data.url).map(Cow::Owned);
                name.into_iter().for_each(&mut also);
            }
            if let Some(id) = string(&v["fields"]["short_id"]) {
                also(Cow::Owned(format!("short:{id}")));
            }
            let before = v["context"].as_array().into_iter().flatten();
            let ids = before.filter_map(|item| string(&item["id"]));
            ids.for_each(|id| also(id.into()));
            if v["subject"].as_str().is_some_and(is_gitlab)
                && let Some((_, rest)) = row.e.data.url.split_once("://")
            {
                let host = rest.split('/').next().unwrap_or_default();
                self.hosts.insert(domain(host));
            }
        }
    }

    /// The item of this name, if anything stored is or names one.
    pub fn get(&self, name: &str) -> Option<N> {
        let found = self.names.get(name);
        let node = found.or_else(|| self.names.get(refs::item(name).as_ref()));
        let node = node.copied();
        if node.is_some_and(|n| !self.nodes[n].events.is_empty()) {
            return node;
        }
        // Sentry's id can look like a Jira key.
        let key = name.strip_prefix("jira:issue:");
        let short = key.and_then(|key| self.names.get(format!("short:{key}").as_str()));
        short.copied().or(node)
    }
    fn get_or_add(&mut self, name: Cow<'a, str>) -> Option<N> {
        if refs::is_place(&name) {
            return None;
        }
        if let Some(node) = self.get(&name) {
            return Some(node);
        }
        // Any other link can be to a page that everybody knows.
        let (system, _, key) = refs::split(&name);
        let other = !matches!(system, "url" | "short") && !key.is_empty();
        let what = What::of_name(refs::item(&name).as_ref());
        let what = what.or(other.then_some(What::Other))?;
        let junk = refs::is_junk(&name);
        let name = match refs::item(&name) {
            Cow::Owned(item) => Cow::Owned(item),
            Cow::Borrowed(_) => name,
        };
        (!junk).then(|| self.add(name, what))
    }
    fn link(&mut self, from: N, to: N, by: usize) {
        if from == to {
            return;
        }
        let row = &mut self.rows[by];
        if row.node == from {
            if row.names.contains(&to) {
                return;
            }
            row.names.push(to);
        }
        let out = &mut self.nodes[from].out;
        let at = *self.edges.entry((from, to)).or_insert(out.len());
        match out.get_mut(at) {
            Some(link) => link.count += 1,
            None => out.push(Link { to, by, count: 1 }),
        }
    }

    /// Follows what each event names, in its refs and in its texts.
    /// `seen` has the ids of texts that must not be read.
    fn read(&mut self, mut seen: HashSet<&'a str>, clock: &Clock) {
        // These are read as events.
        let own = self.rows.iter().map(|row| &v1(row.e)["id"]);
        seen.extend(own.filter_map(string));
        for by in 0..self.rows.len() {
            if by % 256 == 0 && clock.late() {
                break;
            }
            let (e, node) = (self.rows[by].e, self.rows[by].node);
            // A line of a log is full of names that only look like others.
            if self.nodes[node].what == What::Log {
                continue;
            }
            let v = v1(e);
            let mut texts = vec![e.data.title.as_str(), &e.data.body];
            // What was said before the first stored event.
            for item in v["context"].as_array().into_iter().flatten() {
                if let Some(id) = string(&item["id"])
                    && seen.insert(id)
                    && let Some(text) = item["text"].as_str()
                {
                    texts.push(text);
                }
            }
            let gitlab = self.nodes[node].name.clone();
            let project = match refs::split(&gitlab) {
                ("gitlab", "mr", key) => key.split_once('!').map(|(path, _)| path),
                _ => None,
            };
            let (mut names, mut elsewhere) = (vec![], vec![]);
            for text in texts {
                let text = text.split_at(text.floor_char_boundary(READ)).0;
                refs::read(text, project, &mut |named| {
                    let away = is_gitlab(&named.name)
                        && !self.hosts.is_empty()
                        && named
                            .host
                            .is_some_and(|host| !self.hosts.contains(&domain(host)));
                    if away {
                        elsewhere.push(named.name);
                    } else {
                        names.push((named.name, named.also));
                    }
                });
            }
            for (name, also) in names {
                elsewhere.retain(|other| *other != name);
                let Some(to) = self.get_or_add(Cow::Owned(name)) else {
                    continue;
                };
                self.link(node, to, by);
                if let Some(also) = also {
                    self.names.entry(Cow::Owned(also)).or_insert(to);
                }
            }
            for name in strings(&v["refs"]) {
                // The bridges don't look where a link goes.
                if !elsewhere.iter().any(|other| other == name)
                    && let Some(to) = self.get_or_add(Cow::Borrowed(name))
                {
                    self.link(node, to, by);
                }
            }
            if self.nodes[node].what == What::Ticket
                && let Some(parent) = string(&v["fields"]["parent"])
                && let Some((system, _)) = self.nodes[node].name.split_once(':')
            {
                let name = format!("{system}:issue:{parent}");
                if let Some(parent) = self.get_or_add(Cow::Owned(name)) {
                    self.nodes[node].parent = Some(parent).filter(|parent| *parent != node);
                    self.link(node, parent, by);
                }
            }
        }
    }

    /// A title names what an item is about, also when the event that brought it isn't stored.
    fn titles(&mut self) {
        for node in 0..self.nodes.len() {
            let Some(newest) = self.nodes[node].events.last().map(|row| self.rows[*row].e) else {
                continue;
            };
            let by = self.main(node);
            let v = v1(newest);
            if self.nodes[node].what == What::Log {
                continue;
            }
            let mut found = vec![];
            let title = v["subject_title"].as_str().unwrap_or_default();
            refs::read(title, None, &mut |named| found.push(named.name));
            let mut tickets = vec![];
            for name in found {
                if let Some(to) = self.get_or_add(Cow::Owned(name)) {
                    self.link(node, to, by);
                    if self.nodes[to].what == What::Ticket && to != node && !tickets.contains(&to) {
                        tickets.push(to);
                    }
                }
            }
            if self.nodes[node].what != What::Change {
                continue;
            }
            if tickets.is_empty() {
                let branch = v["fields"]["source_branch"].as_str().unwrap_or_default();
                let parts = branch.split('/').take(8);
                let known = |name: String| self.names.get(name.as_str()).copied();
                let ticket = parts.filter_map(refs::small_key).find_map(known);
                if let Some(ticket) = ticket.filter(|ticket| *ticket != node) {
                    self.link(node, ticket, by);
                    tickets.push(ticket);
                }
            }
            self.nodes[node].tickets = tickets;
        }
    }

    /// The tickets and merge requests that an item is about, each by the ticket that it is for.
    fn topics(&self, n: N) -> BTreeSet<N> {
        let top = |family: N| self.nodes[family].parent.unwrap_or(family);
        let links = self.nodes[n].out.iter().map(|link| link.to);
        let links = links.filter(|to| matches!(self.nodes[*to].what, What::Ticket | What::Change));
        let mut topics: BTreeSet<N> = links.map(|to| top(self.family(to).unwrap_or(to))).collect();
        topics.extend(self.family(n).map(top));
        topics
    }

    /// Notes who is named by whom, and which items connect what isn't related.
    fn weigh(&mut self, most: usize) {
        for from in 0..self.nodes.len() {
            for at in 0..self.nodes[from].out.len() {
                let link = self.nodes[from].out[at];
                self.nodes[link.to].into.push(Link { to: from, ..link });
            }
        }
        let topics: Vec<_> = (0..self.nodes.len()).map(|n| self.topics(n)).collect();
        for n in 0..self.nodes.len() {
            let node = &self.nodes[n];
            let own = [Some(n), node.parent];
            let (mut parts, mut loyal, mut others, mut strange) = (0, 0, 0, 0);
            for link in &node.into {
                let from = &self.nodes[link.to];
                if matches!(from.what, What::Build | What::Log) {
                    continue;
                }
                let only = topics[link.to]
                    .iter()
                    .all(|topic| own.contains(&Some(*topic)));
                match node.what {
                    _ if from.parent == Some(n) => parts += 1,
                    // Whatever is only about this ticket makes it a big project, and no hub.
                    What::Ticket if only => loyal += 1,
                    _ => others += 1,
                }
                // A release that others name beside their own ticket.
                strange += usize::from(self.family(link.to).is_some_and(|family| family != n));
            }
            strange -= parts.min(strange);
            let hub = parts > most
                || others > most
                || loyal > 5 * most
                || strange >= LIST && strange * 2 >= others + loyal;
            let foreign = topics[n]
                .iter()
                .filter(|topic| !own.contains(&Some(**topic)));
            let list = foreign.count() > LIST;
            (self.nodes[n].hub, self.nodes[n].list) = (hub, list);
        }
    }

    /// The ticket that an item is work for, or is.
    pub fn family(&self, n: N) -> Option<N> {
        let node = &self.nodes[n];
        match node.what {
            What::Ticket => Some(n),
            _ => node.tickets.first().copied(),
        }
    }
    /// Whether an item is part of the work for a ticket.
    pub fn is_kin(&self, n: N, ticket: N) -> bool {
        let family = self.family(n);
        family == Some(ticket) || family.is_some_and(|f| self.nodes[f].parent == Some(ticket))
    }
    /// The event that is the item itself, or else its first.
    pub fn main(&self, n: N) -> usize {
        let node = &self.nodes[n];
        let own = |row: &&usize| self.rows[**row].e.data.key == *node.name;
        let first = node.events.first();
        *node.events.iter().find(own).or(first).unwrap_or(&0)
    }

    /// What people call an item. Only names and numbers, and no text that somebody wrote.
    pub fn label(&self, n: N) -> String {
        let node = &self.nodes[n];
        let last = node.events.last().map(|row| self.rows[*row].e);
        let field = |key: &str| {
            let text = last.map(|e| &v1(e)["fields"][key]).and_then(Value::as_str);
            let text = text.and_then(refs::short_id);
            text.map(str::to_owned)
        };
        let (system, kind, key) = refs::split(&node.name);
        match (system, node.what) {
            ("jira", What::Ticket) => cleaned(key, 40),
            ("gitlab" | "github", What::Change | What::Ticket) => {
                let at = key.rfind(['!', '#']).unwrap_or_default();
                cleaned(key.split_at(at).1, 40)
            }
            ("sentry", What::Alert) => field("short_id").unwrap_or("a Sentry issue".into()),
            ("splunk", What::Alert) => format!("the alert {}", cleaned(key, 60)),
            (_, What::Thread) => {
                let place = last.map(|e| &v1(e)["location"]["label"]);
                let place = place.and_then(Value::as_str).unwrap_or_default();
                if last.is_some_and(|e| v1(e)["kind"] == "message.dm") {
                    "a direct message".into()
                } else if place.starts_with('#') {
                    format!("a thread in {}", cleaned(place, 40))
                } else {
                    "a thread".into()
                }
            }
            (_, What::Ticket) => format!("the {system} ticket {}", cleaned(key, 40)),
            (_, What::Build) => "a pipeline".into(),
            _ if kind.is_empty() => "another event".into(),
            _ => "a linked item".into(),
        }
    }

    /// Why an event belongs with the items that `inside` knows: it names one of them.
    pub fn mention(&self, row: usize, inside: impl Fn(N) -> bool) -> Option<String> {
        let row = &self.rows[row];
        let node = &self.nodes[row.node];
        let near = row.names.iter().copied().filter(|n| inside(*n));
        // First what it is work for, then tickets, merge requests…
        let own = |n: N| node.tickets.contains(&n);
        let best = near.min_by_key(|n| (!own(*n), node.parent == Some(*n), self.nodes[*n].what))?;
        let label = self.label(best);
        Some(match node.what {
            What::Build => format!("Ran for {label}"),
            _ if node.parent == Some(best) => format!("Part of {label}"),
            _ if self.nodes[best].what == What::Thread => format!("Links to {label}"),
            _ => format!("Mentions {label}"),
        })
    }

    /// The people of the events, by bridge and id, without bots and the user.
    pub fn people(&self) -> BTreeMap<(Id, &'a str), &'a Value> {
        let mut people = BTreeMap::new();
        for row in &self.rows {
            if let Some(id) = person(row.e) {
                people.entry(id).or_insert(&v1(row.e)["actor"]);
            }
        }
        people
    }
}

fn is_gitlab(name: &str) -> bool {
    let (system, kind, _) = refs::split(name);
    system == "gitlab" && matches!(kind, "mr" | "issue" | "pipeline")
}
/// Who else did something, apart from bots.
pub(super) fn person(e: &Event) -> Option<(Id, &str)> {
    let actor = &v1(e)["actor"];
    let other = actor["is_me"] != true && actor["is_bot"] != true;
    let id = string(&actor["id"]).or_else(|| string(&actor["name"]));
    id.filter(|_| other).map(|id| (e.connection, id))
}
/// A title without the name of the place, which a message has in front of its own words or instead
/// of them. That "#payments" is about payments says nothing about what somebody writes there.
pub(super) fn own_title<'a>(title: &'a str, v: &Value) -> &'a str {
    let place = v["location"]["label"].as_str().unwrap_or_default();
    match title.strip_prefix(place).filter(|_| !place.is_empty()) {
        Some("") => "",
        Some(rest) => rest.strip_prefix(": ").unwrap_or(title),
        None => title,
    }
}
/// The title of an item, without its number or its channel. A thread can have only a channel, and
/// then it is what the event says.
pub(super) fn title(e: &Event) -> String {
    let v = v1(e);
    let place = v["location"]["label"].as_str().unwrap_or_default();
    let whole = v["subject_title"].as_str().filter(|s| !s.is_empty());
    let whole = whole.unwrap_or(&e.data.title);
    let body = Some(e.data.body.as_str()).filter(|body| !body.trim().is_empty());
    let whole = body.filter(|_| whole == place).unwrap_or(whole);
    let place = Some(place).filter(|place| !place.is_empty());
    let text = place.and_then(|place| whole.strip_prefix(place)?.strip_prefix(": "));
    let mut text = text.unwrap_or(whole).trim();
    loop {
        let (first, rest) = text.split_once(' ').unwrap_or((text, ""));
        let name = first.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let mut is_key = matches!(name, "Draft" | "WIP" | "Resolve");
        is_key |= first.starts_with('!') && name.bytes().all(|b| b.is_ascii_digit());
        is_key |= v["fields"]["short_id"] == name;
        refs::read(first, None, &mut |named| {
            is_key |= !named.name.contains("short:")
        });
        let rest = rest.trim_start_matches(['-', ':', '–', '—', ' ']);
        if !is_key || rest.is_empty() {
            break;
        }
        text = rest;
    }
    cleaned(line(text, 400).trim_matches('"'), 80)
}
