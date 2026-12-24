//! The search for what belongs to a clue.
use super::{
    Limits,
    clue::{self, Clue, Word, each_word, stem},
    graph::{Clock, Graph, Link, N, What, own_title, person, v1},
    refs,
};
use crate::{
    discovery::Reason,
    domain::{Event, Time},
    event,
};
use armageddon_proto::text::cleaned;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

const DAY: Time = 86_400;
/// How much of a possible item is shown.
const SHOWN: usize = 5;
/// Descriptions that fit more groups than this are too vague to start from.
const ANCHORS: usize = 3;

/// What belongs to a clue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// Best first: the sure ones, the closest items first and each by time, and then those that
    /// are only possible.
    pub matches: Vec<Reason>,
    /// The references that were followed, in the bridges' own form.
    pub explored: Vec<String>,
    /// References that the sure matches or the clue name, and of which nothing is stored.
    pub missing: Vec<String>,
    /// What was left out because of a limit, in plain words. Empty when nothing was.
    pub cut: Vec<String>,
}

/// How an item was found.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    /// The clue names it.
    Named,
    /// The workstream has some of it.
    Linked,
    /// It has the words of the clue.
    Words,
    /// That item names it.
    From(N),
    /// It names an item of the group.
    Names,
}
#[derive(Clone, Copy, Debug)]
struct Visit {
    how: How,
    depth: usize,
    sure: bool,
    /// Whether what it names belongs here too.
    follow: bool,
    /// The ticket that the work is for. Another one is another project, until something says more.
    ticket: Option<N>,
    seed: N,
}

struct Walk<'g, 'a> {
    g: &'g Graph<'a>,
    limits: &'g Limits,
    clock: &'g Clock,
    seen: HashMap<N, Visit>,
    order: Vec<N>,
    queue: VecDeque<N>,
    followed: Vec<N>,
    linked: usize,
    hubs: BTreeSet<N>,
    /// The tickets that the workstream works on.
    tickets: BTreeSet<N>,
    full: bool,
    deep: bool,
}
impl<'g, 'a> Walk<'g, 'a> {
    fn new(g: &'g Graph<'a>, limits: &'g Limits, clock: &'g Clock) -> Self {
        Self {
            g,
            limits,
            clock,
            seen: HashMap::new(),
            order: vec![],
            queue: VecDeque::new(),
            followed: vec![],
            linked: 0,
            hubs: BTreeSet::new(),
            tickets: BTreeSet::new(),
            full: false,
            deep: false,
        }
    }
    fn start(&mut self, n: N, how: How) {
        let node = &self.g.nodes[n];
        let visit = Visit {
            how,
            depth: 0,
            sure: true,
            follow: !matches!(node.what, What::Build | What::Log),
            ticket: self.g.family(n),
            seed: n,
        };
        if how == How::Linked {
            self.tickets.extend(visit.ticket);
        }
        self.go(n, visit);
    }
    fn go(&mut self, n: N, new: Visit) {
        if let Some(old) = self.seen.get_mut(&n) {
            let more = new.follow && !old.follow;
            if more || new.sure && !old.sure {
                *old = new;
            }
            if more {
                self.queue.push_back(n);
            }
            return;
        }
        // What it starts from doesn't count: a workstream can have many items.
        if new.depth > 0 {
            if self.linked >= self.limits.items {
                self.full = true;
                return;
            }
            self.linked += 1;
        }
        self.seen.insert(n, new);
        self.order.push(n);
        if new.follow {
            self.queue.push_back(n);
        }
    }
    fn run(&mut self) {
        while let Some(n) = self.queue.pop_front() {
            if self.clock.late() {
                return;
            }
            let Some(visit) = self.seen.get(&n).copied() else {
                continue;
            };
            let g = self.g;
            let node = &g.nodes[n];
            if visit.depth >= self.limits.depth {
                let links = node.out.iter().chain(&node.into);
                self.deep |= links.into_iter().any(|link| {
                    let to = &g.nodes[link.to];
                    !self.seen.contains_key(&link.to) && !to.events.is_empty()
                });
                continue;
            }
            self.followed.push(n);
            for link in &node.out {
                if let Some(next) = self.step(n, visit, link, true) {
                    self.go(link.to, next);
                }
            }
            for link in &node.into {
                if let Some(next) = self.step(n, visit, link, false) {
                    self.go(link.to, next);
                }
            }
        }
    }

    /// Where a link leads. `out` when `from` names the other item.
    fn step(&mut self, from: N, visit: Visit, link: &Link, out: bool) -> Option<Visit> {
        let g = self.g;
        let (f, t) = (&g.nodes[from], &g.nodes[link.to]);
        if t.refused {
            return None;
        }
        if t.hub {
            self.hubs.insert(link.to);
            return None;
        }
        let first = visit.depth == 0;
        let kin = visit.ticket.is_some_and(|ticket| g.is_kin(link.to, ticket));
        let family = g.family(link.to);
        let talk = out && f.what == What::Thread;
        // A workstream with tickets of its own can talk about others.
        let strange = visit.how == How::Linked && !self.tickets.is_empty() && {
            let mut own = self.tickets.iter();
            !own.any(|ticket| g.is_kin(link.to, *ticket))
        };
        let other = || visit.ticket.is_some() && family.is_some_and(|f| Some(f) != visit.ticket);
        let (sure, follow) = match t.what {
            What::Build | What::Log => (true, false),
            _ if out && f.list && !first => return None,
            // One of many that a list names, or that name something well known.
            _ if out && f.list || !out && f.hub => (true, false),
            _ if !out && t.list => (false, false),
            _ if kin => (true, true),
            // Talk drifts. What else a thread names is only part of this if one message says so.
            What::Ticket if talk && (!first || strange) => (false, false),
            What::Change if talk && strange && family.is_some() => (false, false),
            What::Change if talk && !first => {
                (family.is_none() && self.together(from, link.to), false)
            }
            What::Ticket | What::Change if other() => (true, false),
            _ => (true, true),
        };
        let ticket = visit.ticket.or(family);
        Some(Visit {
            how: if out { How::From(from) } else { How::Names },
            depth: visit.depth + 1,
            sure,
            follow,
            ticket,
            seed: visit.seed,
        })
    }
    /// Whether one event of `from` names this item beside another one that is sure.
    fn together(&self, from: N, to: N) -> bool {
        let sure = |n: &N| *n != to && self.seen.get(n).is_some_and(|visit| visit.sure);
        self.g.nodes[from].events.iter().any(|row| {
            let names = &self.g.rows[*row].names;
            names.contains(&to) && names.len() <= 3 && names.iter().any(sure)
        })
    }
    /// Adds other items that the words fit, with what is linked to them. Many would be too vague.
    fn guess(&mut self, fits: &[Fit]) {
        let g = self.g;
        let new = |fit: &&Fit| fit.good && !self.seen.contains_key(&fit.node);
        let seeds = fits
            .iter()
            .filter(new)
            .filter(|fit| !g.nodes[fit.node].refused);
        let seeds: Vec<_> = seeds.map(|fit| fit.node).take(ANCHORS + 1).collect();
        if seeds.len() > ANCHORS {
            return;
        }
        let limits = Limits {
            depth: 2,
            ..self.limits.clone()
        };
        for seed in seeds {
            let mut more = Walk::new(g, &limits, self.clock);
            more.start(seed, How::Words);
            more.run();
            for n in more.order {
                let visit = more.seen[&n];
                if visit.sure && !self.seen.contains_key(&n) {
                    let sure = false;
                    self.seen.insert(n, Visit { sure, ..visit });
                    self.order.push(n);
                }
            }
        }
    }
    fn is_sure(&self, n: N) -> bool {
        self.seen.get(&n).is_some_and(|visit| visit.sure)
    }
}

/// Which words of a clue an event has, one bit each.
#[derive(Clone, Copy, Debug, Default)]
struct Hit {
    /// In its title or that of its item.
    title: u64,
    /// In its own text.
    body: u64,
    /// Anywhere, with the name of the place.
    all: u64,
    /// By somebody that the clue names.
    person: bool,
}
impl Hit {
    fn own(self) -> u64 {
        self.title | self.body
    }
}

/// How well the words of a clue fit an item.
#[derive(Clone, Copy, Debug)]
struct Fit {
    node: N,
    score: f64,
    /// Whether it is enough to start from.
    good: bool,
}

/// The words of a clue, and where they are.
struct Topic<'c> {
    words: Vec<&'c Word>,
    /// Words that nobody has to use: those that are, or may be, only the name of somebody.
    spare: u64,
    /// How much each says. A word that most events have says little.
    weights: Vec<f64>,
    common: u64,
    hits: Vec<Hit>,
    /// Whether the clue names somebody who did something here.
    people: bool,
}
impl<'c> Topic<'c> {
    fn new(g: &Graph, clue: &'c Clue, clock: &Clock) -> Self {
        let (who, names) = people(g, clue);
        // "payments" is a subject too, when somebody is called so.
        let hinted = |word: &&Word| clue.people.contains(&word.text.to_lowercase());
        let is_name = |word: &&Word| names.contains(&word.text.to_lowercase());
        let both = |word: &&Word| hinted(word) && is_name(word);
        let words: Vec<_> = clue.words.iter().filter(|word| !both(word)).collect();
        let mut topic = Self {
            spare: 0,
            weights: vec![0.; words.len()],
            common: 0,
            hits: vec![Hit::default(); g.rows.len()],
            people: !names.is_empty(),
            words,
        };
        let bits = |fits: &dyn Fn(&&Word) -> bool| -> u64 {
            let words = topic.words.iter().enumerate();
            let words = words.filter(|(_, word)| fits(word));
            words.fold(0, |all, (i, _)| all | 1 << i)
        };
        let names = bits(&is_name);
        let spare = names | bits(&hinted);
        // "what about OAuth": then it is no person after all.
        let all = spare.count_ones() as usize == topic.words.len();
        topic.spare = if all { names } else { spare };
        // Each part of a word has a bit of its own at first.
        let mut parts: HashMap<&str, u64> = HashMap::new();
        let mut needs = vec![];
        for part in topic.words.iter().map(|word| &word.parts) {
            let mut need = 0;
            for part in part {
                let bit = 1 << (parts.len() as u32).min(63);
                need |= *parts.entry(part).or_insert(bit);
            }
            needs.push(need);
        }
        let first = |word: &str| word.chars().next().into_iter().flat_map(char::to_lowercase);
        let firsts: BTreeSet<char> = parts.keys().filter_map(|word| first(word).next()).collect();
        let read = |text: &str| {
            let mut has = 0;
            let text = text.split_at(text.floor_char_boundary(16 * 1024)).0;
            each_word(text, &mut |word| {
                if first(word).next().is_some_and(|c| firsts.contains(&c)) {
                    has |= parts.get(stem(word).as_str()).copied().unwrap_or(0);
                }
            });
            has
        };
        let whole = |has: u64| {
            let words = needs.iter().enumerate();
            let words = words.filter(|(_, need)| has & *need == **need);
            words.fold(0, |all, (i, _)| all | 1 << i)
        };
        let (mut seen, mut any, mut total) = (vec![0usize; topic.words.len()], 0, 0);
        for (at, row) in g.rows.iter().enumerate() {
            if at % 256 == 0 && clock.late() {
                break;
            }
            let hit = &mut topic.hits[at];
            hit.person = person(row.e).is_some_and(|id| who.contains(&id));
            if needs.is_empty() {
                continue;
            }
            let v = v1(row.e);
            let text = |v: &serde_json::Value| read(v.as_str().unwrap_or_default());
            let item = v["subject_title"].as_str().unwrap_or_default();
            let title = read(own_title(&row.e.data.title, v)) | read(own_title(item, v));
            let body = read(&row.e.data.body);
            let place = text(&v["location"]["label"]) | text(&v["fields"]["path"]);
            hit.title = whole(title);
            hit.body = whole(body);
            hit.all = whole(title | body | place);
            any |= hit.all;
            // Thousands of equal lines don't make a word common.
            if g.nodes[row.node].what != What::Log {
                total += 1;
                for (i, seen) in seen.iter_mut().enumerate() {
                    *seen += usize::from(hit.all & 1 << i != 0);
                }
            }
        }
        for (i, seen) in seen.into_iter().enumerate() {
            if any & 1 << i != 0 {
                topic.weights[i] = (1. + total as f64 / seen.max(1) as f64).ln().max(0.1);
            }
            if seen * 10 > total && total >= 100 {
                topic.common |= 1 << i;
            }
        }
        if any & !topic.common == 0 {
            topic.common = 0;
        }
        topic
    }
    fn weight(&self, words: u64) -> f64 {
        let of = |(i, weight): (usize, &f64)| if words & 1 << i == 0 { 0. } else { *weight };
        self.weights.iter().enumerate().map(of).sum()
    }
    /// The items that have words of the clue, best first.
    fn fits(&self, g: &Graph, clue: &Clue) -> Vec<Fit> {
        let whole = self.weight(!0);
        let whole = whole.max(f64::MIN_POSITIVE);
        let needed = self.words.len() - self.spare.count_ones() as usize;
        let needed = match needed {
            0..=2 => needed.max(1),
            n => (n / 2 + 1).min(4),
        };
        let mut fits: Vec<Fit> = vec![];
        for (n, node) in g.nodes.iter().enumerate() {
            if node.what == What::Build {
                continue;
            }
            let mut sum = Hit::default();
            let mut then = false;
            for row in &node.events {
                let hit = self.hits[*row];
                sum.title |= hit.title;
                sum.body |= hit.body;
                sum.all |= hit.all;
                sum.person |= hit.person;
                then |= clue
                    .when
                    .is_some_and(|when| when.has(g.rows[*row].e.data.at));
            }
            // The name of a channel alone says nothing, and neither does a word that all have.
            if sum.own() == 0 || self.words.len() > 1 && sum.own() & !self.common == 0 {
                continue;
            }
            let places = self.weight(sum.all & !sum.own());
            let bodies = self.weight(sum.body & !sum.title);
            let part = (self.weight(sum.title) + 0.85 * bodies + 0.5 * places) / whole;
            let count = (sum.all & !self.spare).count_ones() as usize;
            let good = count >= needed && self.weight(sum.all) >= whole / 2.;
            let more = 0.2 * f64::from(u8::from(sum.person)) + 0.1 * f64::from(u8::from(then));
            // For somebody that the clue names, less will do.
            let least = if sum.person { 0.25 } else { 0.45 };
            if good || self.weight(sum.all) >= least * whole {
                let score = part * (1. + more);
                fits.push(Fit {
                    node: n,
                    score,
                    good: good && !node.hub && !node.list && node.what != What::Log,
                });
            }
        }
        // Of equal ones the latest.
        let last = |fit: &Fit| g.nodes[fit.node].events.last().copied();
        fits.sort_by(|a, b| {
            let score = b.score.total_cmp(&a.score);
            score.then_with(|| last(b).cmp(&last(a)))
        });
        fits
    }
    fn list(&self, words: u64) -> String {
        let has = |(i, word): (usize, &&'c Word)| (words & 1 << i != 0).then(|| word.text.clone());
        let mut words: Vec<_> = self.words.iter().enumerate().filter_map(has).collect();
        words.truncate(4);
        let last = words.pop().unwrap_or_default();
        if words.is_empty() {
            last
        } else {
            format!("{} and {last}", words.join(", "))
        }
    }
}

type Who<'a> = BTreeSet<(crate::domain::Id, &'a str)>;
/// The people that a clue means, and the words that name them. "Dana Kim" isn't every Kim.
fn people<'a>(g: &Graph<'a>, clue: &Clue) -> (Who<'a>, BTreeSet<String>) {
    let single = |word: &&Word| word.parts.len() == 1;
    let words = clue.words.iter().filter(single);
    let words = words.map(|word| word.text.to_lowercase());
    let wanted: BTreeSet<String> = words.chain(clue.people.iter().cloned()).collect();
    let mut fits: Vec<((crate::domain::Id, &str), BTreeSet<&String>)> = vec![];
    if wanted.is_empty() {
        return Default::default();
    }
    for (id, actor) in g.people() {
        let mut has = BTreeSet::new();
        for key in ["name", "display_name"] {
            let name = actor[key].as_str().unwrap_or_default().to_lowercase();
            has.extend(wanted.get(&name));
            let parts = name.split(|c: char| !c.is_alphanumeric());
            has.extend(parts.filter_map(|part| wanted.get(part)));
        }
        if !has.is_empty() {
            fits.push((id, has));
        }
    }
    let most = |word: &String| {
        let have = fits.iter().filter(|(_, has)| has.contains(word));
        have.map(|(_, has)| has.len()).max().unwrap_or_default()
    };
    let best = |(id, has): &(_, BTreeSet<&String>)| {
        has.iter()
            .any(|word| most(word) == has.len())
            .then_some(*id)
    };
    let who = fits.iter().filter_map(best).collect();
    let names = fits
        .iter()
        .flat_map(|(_, has)| has.iter().copied().cloned());
    (who, names.collect())
}

/// How far a time is from the closest of `times`, such as "two days earlier".
pub(super) fn apart(at: Time, times: &[Time]) -> Option<String> {
    let near = times.iter().copied().min_by_key(|t| (t.abs_diff(at), *t))?;
    let days = near.abs_diff(at).saturating_add(DAY as u64 / 2) / DAY as u64;
    let (n, unit) = match days {
        0 => return Some("the same day".into()),
        1..=13 => (days, "day"),
        14..=59 => (days / 7, "week"),
        60..=729 => (days / 30, "month"),
        _ => (days / 365, "year"),
    };
    const WORDS: [&str; 13] = [
        "", "a", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve",
    ];
    let word = usize::try_from(n).ok().and_then(|n| WORDS.get(n).copied());
    let n = word.map_or_else(|| n.to_string(), str::to_owned);
    let many = if n == "a" { "" } else { "s" };
    let way = if at < near { "earlier" } else { "later" };
    Some(format!("{n} {unit}{many} {way}"))
}
/// A day as people write it, with the year when it isn't this one.
pub(super) fn date(at: Time, now: Time) -> String {
    let (Some(day), today) = (clue::day(at), clue::day(now)) else {
        return "an unknown day".into();
    };
    let this = today.is_some_and(|today| {
        use chrono::Datelike;
        today.year() == day.year()
    });
    day.format(if this { "%b %-d" } else { "%b %-d, %Y" })
        .to_string()
}
/// Who did it and about what, for a match that only its words and people make.
pub(super) fn wrote(e: &Event, words: &str, times: &[Time], now: Time) -> String {
    let who = event::who(e).map(|who| cleaned(&who, 40));
    let when = apart(e.data.at, times).unwrap_or_else(|| format!("on {}", date(e.data.at, now)));
    match (who, words) {
        (None, "") => format!("From {}", date(e.data.at, now)),
        (None, words) => format!("Mentions {words}"),
        (Some(who), "") => format!("{who} did this {when}"),
        (Some(who), words) => format!("{who} wrote about {words} {when}"),
    }
}

impl Limits {
    /// Whether the workstream has an event already. The graph leaves out what it must not get.
    fn is_linked(&self, e: &Event) -> bool {
        self.stream.is_some_and(|stream| e.links.contains(&stream))
    }
}

/// Finds the stored events that belong to a clue: what it names, or else the item that its words
/// fit best, and from there everything that the references in both directions lead to.
///
/// Events of a period or of some bridges only are for the caller to choose. Deleted ones are never
/// used. See [`Limits`] for how far it goes.
pub fn find<'a>(
    events: impl IntoIterator<Item = &'a Event>,
    clue: &Clue,
    limits: &Limits,
) -> Found {
    let clock = Clock::new(limits);
    let g = Graph::new(events, limits, &clock);
    let topic = Topic::new(&g, clue, &clock);
    let fits = topic.fits(&g, clue);
    let mut found = Found::default();

    let mut walk = Walk::new(&g, limits, &clock);
    for (n, how) in named(&g, clue, limits, &mut found.missing) {
        walk.start(n, how);
    }
    let by_words = walk.seen.is_empty();
    walk.run();
    if by_words {
        walk = anchored(&g, &fits, limits, &clock);
    }
    walk.guess(&fits);
    found.collect(&g, &walk, &topic, clue, limits);
    found.possible(&g, &walk, &topic, &fits, clue, limits);
    found.notes(&g, &walk, limits, &clock);
    found
}

/// The items that a clue names, and those of the workstream that it is for.
fn named(g: &Graph, clue: &Clue, limits: &Limits, missing: &mut Vec<String>) -> Vec<(N, How)> {
    let mut starts = vec![];
    for name in &clue.refs {
        match g.get(name) {
            Some(n) => starts.push((n, How::Named)),
            // A channel or a project is no item that could be looked up.
            None if refs::is_place(name) => {}
            None => missing.push(name.clone()),
        }
    }
    let known = clue.maybe.iter().filter_map(|name| g.get(name));
    starts.extend(known.map(|n| (n, How::Named)));
    for number in &clue.numbers {
        let sign = format!("!{number}");
        for (n, node) in g.nodes.iter().enumerate() {
            if node.what == What::Change
                && let Some(path) = refs::split(&node.name).2.strip_suffix(&sign)
            {
                let path = path.to_lowercase();
                let project = path.rsplit('/').next();
                let mut words = clue.words.iter().map(|word| word.text.to_lowercase());
                if words.any(|word| word == path || Some(word.as_str()) == project) {
                    starts.push((n, How::Named));
                }
            }
        }
    }
    for row in &g.rows {
        if clue.events.contains(&row.e.id) {
            starts.push((row.node, How::Named));
        } else if limits.is_linked(row.e)
            && !matches!(g.nodes[row.node].what, What::Build | What::Log)
        {
            starts.push((row.node, How::Linked));
        }
    }
    starts
}

/// Starts from the item that the words fit best. Another one that fits as well is as good a
/// guess, but many are none.
fn anchored<'g, 'a>(
    g: &'g Graph<'a>,
    fits: &[Fit],
    limits: &'g Limits,
    clock: &'g Clock,
) -> Walk<'g, 'a> {
    let mut walk = Walk::new(g, limits, clock);
    let good = || {
        fits.iter()
            .filter(|fit| fit.good && !g.nodes[fit.node].refused)
    };
    let best = good().next().map_or(0., |fit| fit.score);
    let mut seeds = vec![];
    for fit in good().take_while(|fit| fit.score >= 0.9 * best) {
        if walk.is_sure(fit.node) {
            continue;
        }
        if seeds.len() == ANCHORS {
            return Walk::new(g, limits, clock);
        }
        seeds.push(fit.node);
        walk.start(fit.node, How::Words);
        walk.run();
    }
    // Words alone are no proof. It takes another item that is linked to this one.
    for seed in seeds {
        let linked = walk.seen.iter().filter(|(n, visit)| {
            let node = &g.nodes[**n];
            let stored = !node.events.is_empty() && !matches!(node.what, What::Build | What::Log);
            stored && visit.sure && visit.seed == seed
        });
        if linked.count() < 2 {
            let alone = walk.seen.values_mut().filter(|visit| visit.seed == seed);
            alone.for_each(|visit| visit.sure = false);
        }
    }
    walk
}

impl Found {
    /// Takes in the items that references led to.
    fn collect(&mut self, g: &Graph, walk: &Walk, topic: &Topic, clue: &Clue, limits: &Limits) {
        let mut order = walk.order.clone();
        order.sort_by_key(|n| {
            let visit = &walk.seen[n];
            let side = matches!(g.nodes[*n].what, What::Build | What::Log);
            (!visit.sure, visit.depth, side)
        });
        let (mut more, mut maybe) = (0, 0);
        for n in order {
            let (node, visit) = (&g.nodes[n], walk.seen[&n]);
            if visit.sure && node.events.is_empty() {
                let name = node.name.to_string();
                if !self.missing.contains(&name) {
                    self.missing.push(name);
                }
            }
            let main = g.main(n);
            let mut rows: Vec<usize> = node.events.clone();
            rows.retain(|row| !limits.is_linked(g.rows[*row].e));
            let sure_now = self.matches.len() - maybe;
            let room = if visit.sure {
                limits.events - sure_now.min(limits.events)
            } else if visit.how == How::Words {
                limits.possible - maybe.min(limits.possible)
            } else {
                SHOWN.min(limits.possible - maybe.min(limits.possible))
            };
            if rows.len() > room {
                more += rows.len() - room;
                // The beginning, what says why, and then the latest.
                let says = |row: usize| g.rows[row].names.iter().any(|n| walk.is_sure(*n));
                rows.sort_by_key(|row| (*row != main, !says(*row), std::cmp::Reverse(*row)));
                rows.truncate(room);
                rows.sort_unstable();
            }
            maybe += if visit.sure { 0 } else { rows.len() };
            for row in rows {
                let e = g.rows[row].e;
                let picked = clue.events.contains(&e.id);
                let why = if picked {
                    "You named it".into()
                } else {
                    why(g, walk, topic, visit, row, main, clue.at)
                };
                self.matches.push(Reason {
                    event: e.id,
                    why,
                    sure: visit.sure || picked,
                });
            }
        }
        if more > 0 {
            self.cut.push(format!(
                "{more} more events of these items were left out. Only the closest are listed."
            ));
        }
        let names = |n: &N| g.nodes[*n].name.to_string();
        self.explored = walk.followed.iter().map(names).collect();
        self.explored.sort_unstable();
        self.explored.dedup();
    }

    /// Adds what only its words, people and dates speak for.
    fn possible(
        &mut self,
        g: &Graph,
        walk: &Walk,
        topic: &Topic,
        fits: &[Fit],
        clue: &Clue,
        limits: &Limits,
    ) {
        let mut times: Vec<Time> = vec![];
        for n in walk.order.iter().filter(|n| walk.is_sure(**n)) {
            times.extend(g.nodes[*n].events.iter().map(|row| g.rows[*row].e.data.at));
        }
        let used = self.matches.iter().filter(|m| !m.sure).count();
        let mut room = limits.possible.saturating_sub(used);
        let mut more = false;
        let offered = |row: &usize| !limits.is_linked(g.rows[*row].e);
        // A watched search can have thousands of lines that say the same.
        let mut lines: BTreeMap<&str, usize> = BTreeMap::new();
        for fit in fits.iter().filter(|fit| !walk.seen.contains_key(&fit.node)) {
            let node = &g.nodes[fit.node];
            let main = g.main(fit.node);
            // All events of an item have its title.
            let says = |row: &usize| {
                let hit = topic.hits[*row];
                hit.body != 0 || *row == main && hit.title != 0
            };
            let mut rows: Vec<usize> = node.events.iter().copied().filter(offered).collect();
            rows.retain(says);
            rows.sort_by_key(|row| {
                let hit = topic.hits[*row];
                let words = hit.own().count_ones();
                (!hit.person, std::cmp::Reverse(words), *row)
            });
            rows.truncate(SHOWN);
            rows.sort_unstable();
            for row in rows {
                let e = g.rows[row].e;
                if node.what == What::Log {
                    let subject = v1(e)["subject"].as_str().unwrap_or_default();
                    let lines = lines.entry(subject).or_default();
                    *lines += 1;
                    if *lines > 3 {
                        continue;
                    }
                }
                if room == 0 {
                    more = true;
                    break;
                }
                room -= 1;
                let words = topic.list(topic.hits[row].own());
                let why = if topic.hits[row].person {
                    wrote(e, &words, &times, clue.at)
                } else {
                    format!("Mentions {words}")
                };
                self.matches.push(Reason {
                    event: e.id,
                    why,
                    sure: false,
                });
            }
        }
        // Without anything to look for, a name or a date is all there is.
        let only_names = topic.words.len() == topic.spare.count_ones() as usize;
        let nothing = only_names && walk.order.is_empty();
        if nothing && (topic.people || clue.when.is_some()) {
            let fits = |row: &usize| {
                let e = g.rows[*row].e;
                let then = clue.when.is_none_or(|when| when.has(e.data.at));
                let mine = v1(e)["actor"]["is_me"] == true || v1(e)["mentions_me"] == true;
                then && if topic.people {
                    topic.hits[*row].person
                } else {
                    mine
                }
            };
            let listed: BTreeSet<_> = self.matches.iter().map(|m| m.event).collect();
            let new = |row: &usize| !listed.contains(&g.rows[*row].e.id);
            let mut rows = (0..g.rows.len()).rev().filter(fits).filter(offered);
            let mut rows = rows.by_ref().filter(new);
            for row in rows.by_ref().take(room) {
                let e = g.rows[row].e;
                let sure = false;
                let why = wrote(e, "", &[], clue.at);
                let event = e.id;
                self.matches.push(Reason { event, why, sure });
            }
            more |= rows.next().is_some();
        }
        if more {
            self.cut.push("More possible matches were left out.".into());
        }
    }

    fn notes(&mut self, g: &Graph, walk: &Walk, limits: &Limits, clock: &Clock) {
        if walk.full {
            self.cut.push(format!(
                "The search stopped after {} linked items.",
                limits.items
            ));
        }
        if walk.deep {
            self.cut.push(format!(
                "Links more than {} steps away were not followed.",
                limits.depth
            ));
        }
        for hub in walk.hubs.iter().filter(|hub| !walk.seen.contains_key(hub)) {
            let (label, count) = (g.label(*hub), g.nodes[*hub].into.len());
            self.cut.push(format!(
                "{count} items name {label}, so it was not followed."
            ));
        }
        if clock.was_late() {
            self.cut
                .push("The search took too long and ended early.".into());
        }
    }
}

/// Why an event of an item that references led to belongs here.
fn why(
    g: &Graph,
    walk: &Walk,
    topic: &Topic,
    visit: Visit,
    row: usize,
    main: usize,
    now: Time,
) -> String {
    let node = &g.nodes[g.rows[row].node];
    let mention = g.mention(row, |n| walk.is_sure(n) && n != g.rows[row].node);
    let mention = mention.or_else(|| {
        // Not linked to the group, but to another item that the words fit.
        let near = |n: N| {
            walk.seen
                .get(&n)
                .is_some_and(|near| near.seed == visit.seed)
        };
        g.mention(row, |n| !visit.sure && near(n) && n != g.rows[row].node)
    });
    match visit.how {
        How::Named if row == main => match node.what {
            What::Thread => "You named this thread".into(),
            _ => format!("You named {}", g.label(g.rows[row].node)),
        },
        How::Words if topic.hits[row].own() != 0 && (row == main || topic.hits[row].body != 0) => {
            let words = topic.list(topic.hits[row].own());
            if topic.hits[row].person {
                wrote(g.rows[row].e, &words, &[], now)
            } else {
                format!("Mentions {words}")
            }
        }
        How::From(from) if row == main && mention.is_none() => {
            format!("Linked from {}", g.label(from))
        }
        How::Names if !visit.sure && node.list && mention.is_some() => {
            format!("{} among many others", mention.unwrap_or_default())
        }
        _ => mention.unwrap_or_else(|| node.what.same().into()),
    }
}
