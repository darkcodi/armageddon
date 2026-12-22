//! A bridge schema as a graph of its subschemas, and the rules that bound what checking a value
//! against it costs (SPEC §8.1). Pure: it reads the schema as JSON and knows nothing of the daemon,
//! so `armctl bridge check` can run the same rules before a bridge ever says hello.
//!
//! A subschema applies to a value either *in place* (`allOf`, `anyOf`, `oneOf`, `not`, `if`,
//! `then`, `else`, `dependentSchemas`, `$ref`: to the same value) or to a *child* of it
//! (`properties`, `patternProperties`, `additionalProperties`, `prefixItems`, `items`,
//! `contains`, `propertyNames`). The rules:
//!
//! - **No cycle in place.** A `$ref` cycle that never moves to a child never ends; the JSON Schema
//!   implementation cuts it short with a guard, and doesn't memoize what it cut, so its cost can
//!   double at each turn.
//! - **At most [`MAX_APPLICATIONS`] applications per value.** Walking from the root, through every
//!   child step a value can take, the subschemas that apply to one value are counted once per
//!   way they are reached, and each weighs [`weight`]. A value can never be checked against more,
//!   whatever the validator memoizes, so checking a value costs at most that many subschemas'
//!   own keywords, each of which costs at most the value's size.
//! - **At most [`MAX_UNIQUE`] `uniqueItems` on a value and the arrays around it.** A
//!   `uniqueItems` hashes every value under the array it applies to, so each value is read once
//!   for each one applied to it or to an array it is in, counted once per way it is reached. One
//!   applied in place from a `$ref` cycle that descends into the value would apply at every level
//!   of it, so that is refused in its own words.
//! - **Only what this graph models.** `$id` below the root, `$dynamicRef`, `$dynamicAnchor`,
//!   `unevaluatedProperties`, `unevaluatedItems`, `dependencies` and `additionalItems` are
//!   refused: either the graph can't follow them as the validator does, or (the `unevaluated`
//!   pair) what they cost depends on how the validator learns what other branches evaluated.
//!
//! The walk over-approximates: every `patternProperties` subschema is taken to apply to every
//! member, and `if`, `then` and `else` all apply. So it may refuse a schema that would be cheap,
//! never accept one that isn't.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde_json::Value;

/// The most subschema applications one value may meet, counted once per way each is reached.
pub const MAX_APPLICATIONS: u64 = 64;

/// The most `uniqueItems` that may apply to one value and to the arrays it is in, counted once
/// per way each is reached: each hashes every value under its array.
pub const MAX_UNIQUE: u64 = 4;

/// The most work the walk itself does before it gives up on a schema: a schema whose sets of
/// subschemas per value keep changing is refused rather than explored without end.
const MAX_WORK: u64 = 1 << 22;

/// Why a schema is refused: where in it, as a JSON pointer (`/$defs/a/$ref`; empty for the whole
/// schema), and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub at: String,
    pub message: String,
}

impl Refusal {
    fn new(at: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            message: message.into(),
        }
    }
}

/// Checks the rules above.
#[cfg(test)]
pub fn check(schema: &Value) -> Result<(), Refusal> {
    Graph::build(schema)?.check()
}

/// How a child edge picks which children of a value its subschema applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Child {
    /// `properties.<name>`.
    Property(String),
    /// A `patternProperties` subschema: taken to match every name.
    PatternProperty,
    /// `additionalProperties`: names its subschema's `properties` doesn't list.
    AdditionalProperty,
    /// `prefixItems[i]`.
    Item(usize),
    /// `items`: the items past `prefixItems`, which has this many.
    ItemsFrom(usize),
    /// `contains`: every item.
    Contains,
    /// `propertyNames`: each member's name.
    PropertyName,
}

/// A subschema: where it is, what it is, and what it applies.
#[derive(Debug)]
pub struct Node<'s> {
    /// Its JSON pointer in the schema.
    pub pointer: String,
    pub value: &'s Value,
    /// The subschemas it applies in place, with the keyword (`$ref` for a reference).
    pub in_place: Vec<(usize, &'static str)>,
    /// The subschemas it applies to a child.
    pub children: Vec<(usize, Child)>,
    /// The names its `properties` lists.
    pub properties: BTreeSet<String>,
    pub weight: u64,
}

/// A schema's subschemas: those reached from its root, and those its references reach.
#[derive(Debug)]
pub struct Graph<'s> {
    pub nodes: Vec<Node<'s>>,
    by_pointer: HashMap<String, usize>,
}

/// Keywords whose value is one subschema applied in place.
const IN_PLACE_ONE: [&str; 4] = ["not", "if", "then", "else"];
/// Keywords whose value is a list of subschemas applied in place.
const IN_PLACE_LIST: [&str; 3] = ["allOf", "anyOf", "oneOf"];
/// Keywords the graph can't follow as the validator does, or whose cost it can't bound.
const REFUSED: [(&str, &str); 7] = [
    (
        "patternProperties",
        "patternProperties isn't supported in a bridge schema; use propertyNames with a pattern, \
         and additionalProperties",
    ),
    (
        "$dynamicRef",
        "dynamic references aren't supported in a bridge schema; use $ref",
    ),
    (
        "$dynamicAnchor",
        "dynamic anchors aren't supported in a bridge schema; use $anchor",
    ),
    (
        "unevaluatedProperties",
        "unevaluatedProperties isn't supported in a bridge schema; use additionalProperties",
    ),
    (
        "unevaluatedItems",
        "unevaluatedItems isn't supported in a bridge schema; use items",
    ),
    (
        "dependencies",
        "dependencies isn't a draft 2020-12 keyword; use dependentRequired or dependentSchemas",
    ),
    (
        "additionalItems",
        "additionalItems isn't a draft 2020-12 keyword; use items after prefixItems",
    ),
];

impl<'s> Graph<'s> {
    /// The graph of `schema`, refusing what it can't follow.
    pub fn build(schema: &'s Value) -> Result<Self, Refusal> {
        let mut graph = Graph {
            nodes: Vec::new(),
            by_pointer: HashMap::new(),
        };
        let mut anchors: HashMap<String, usize> = HashMap::new();
        // References whose target is an anchor, resolved once every subschema is known.
        let mut by_anchor: Vec<(usize, String, String)> = Vec::new();
        let mut queue: VecDeque<usize> = VecDeque::new();
        graph.add(String::new(), schema, &mut queue);
        while let Some(index) = queue.pop_front() {
            let (pointer, value) = {
                let node = &graph.nodes[index];
                (node.pointer.clone(), node.value)
            };
            let Value::Object(map) = value else {
                continue;
            };
            for (keyword, message) in REFUSED {
                if map.contains_key(keyword) {
                    return Err(Refusal::new(
                        format!("{pointer}/{}", escape(keyword)),
                        message,
                    ));
                }
            }
            if !pointer.is_empty() && map.contains_key("$id") {
                return Err(Refusal::new(
                    format!("{pointer}/$id"),
                    "a bridge schema is one resource: $id only at its root",
                ));
            }
            if let Some(Value::String(name)) = map.get("$anchor") {
                anchors.insert(name.clone(), index);
            }
            let at = |keyword: &str| format!("{pointer}/{}", escape(keyword));
            let mut in_place = Vec::new();
            let mut children = Vec::new();
            for keyword in IN_PLACE_ONE {
                if let Some(sub) = map.get(keyword) {
                    in_place.push((graph.add(at(keyword), sub, &mut queue), keyword));
                }
            }
            for keyword in IN_PLACE_LIST {
                if let Some(Value::Array(subs)) = map.get(keyword) {
                    for (i, sub) in subs.iter().enumerate() {
                        let node = graph.add(format!("{}/{i}", at(keyword)), sub, &mut queue);
                        in_place.push((node, keyword));
                    }
                }
            }
            if let Some(Value::Object(subs)) = map.get("dependentSchemas") {
                for (name, sub) in subs {
                    let node = graph.add(
                        format!("{}/{}", at("dependentSchemas"), escape(name)),
                        sub,
                        &mut queue,
                    );
                    in_place.push((node, "dependentSchemas"));
                }
            }
            let mut properties = BTreeSet::new();
            if let Some(Value::Object(subs)) = map.get("properties") {
                for (name, sub) in subs {
                    let node = graph.add(
                        format!("{}/{}", at("properties"), escape(name)),
                        sub,
                        &mut queue,
                    );
                    children.push((node, Child::Property(name.clone())));
                    properties.insert(name.clone());
                }
            }
            if let Some(Value::Object(subs)) = map.get("patternProperties") {
                for (pattern, sub) in subs {
                    let node = graph.add(
                        format!("{}/{}", at("patternProperties"), escape(pattern)),
                        sub,
                        &mut queue,
                    );
                    children.push((node, Child::PatternProperty));
                }
            }
            let mut prefix = 0;
            if let Some(Value::Array(subs)) = map.get("prefixItems") {
                prefix = subs.len();
                for (i, sub) in subs.iter().enumerate() {
                    let node = graph.add(format!("{}/{i}", at("prefixItems")), sub, &mut queue);
                    children.push((node, Child::Item(i)));
                }
            }
            for (keyword, child) in [
                ("additionalProperties", Child::AdditionalProperty),
                ("items", Child::ItemsFrom(prefix)),
                ("contains", Child::Contains),
                ("propertyNames", Child::PropertyName),
            ] {
                if let Some(sub) = map.get(keyword) {
                    children.push((graph.add(at(keyword), sub, &mut queue), child));
                }
            }
            if let Some(Value::Object(defs)) = map.get("$defs") {
                for (name, sub) in defs {
                    graph.add(format!("{}/{}", at("$defs"), escape(name)), sub, &mut queue);
                }
            }
            if let Some(Value::String(target)) = map.get("$ref") {
                match fragment(target) {
                    Some(Fragment::Pointer(target_pointer)) => {
                        let Some(sub) = schema.pointer(&target_pointer) else {
                            return Err(Refusal::new(
                                at("$ref"),
                                format!("{target} points at nothing in this schema"),
                            ));
                        };
                        in_place.push((graph.add(target_pointer, sub, &mut queue), "$ref"));
                    }
                    Some(Fragment::Anchor(name)) => by_anchor.push((index, name, at("$ref"))),
                    None => {
                        return Err(Refusal::new(
                            at("$ref"),
                            format!("{target} isn't a reference this check can follow"),
                        ));
                    }
                }
            }
            let node = &mut graph.nodes[index];
            node.in_place = in_place;
            node.children = children;
            node.properties = properties;
        }
        for (index, name, at) in by_anchor {
            let Some(&target) = anchors.get(&name) else {
                return Err(Refusal::new(
                    at,
                    format!("no subschema has the $anchor {name}"),
                ));
            };
            graph.nodes[index].in_place.push((target, "$ref"));
        }
        Ok(graph)
    }

    /// The node at `pointer`, added (and queued for its keywords) if new.
    fn add(&mut self, pointer: String, value: &'s Value, queue: &mut VecDeque<usize>) -> usize {
        if let Some(&index) = self.by_pointer.get(&pointer) {
            return index;
        }
        let index = self.nodes.len();
        self.by_pointer.insert(pointer.clone(), index);
        self.nodes.push(Node {
            pointer,
            value,
            in_place: Vec::new(),
            children: Vec::new(),
            properties: BTreeSet::new(),
            weight: weight(value),
        });
        queue.push_back(index);
        index
    }

    /// Checks the rules in the module's docs on a graph [`Graph::build`] accepted.
    pub fn check(&self) -> Result<(), Refusal> {
        self.no_cycle_in_place()?;
        self.no_unique_in_a_cycle()?;
        self.applications()
    }

    /// Whether `node` asks for unique items.
    fn unique(&self, node: usize) -> bool {
        self.nodes[node].value.get("uniqueItems") == Some(&Value::Bool(true))
    }

    /// Refuses a `uniqueItems` applied in place from a node on a cycle: the cycle descends (one in
    /// place is refused before), so it would apply again at each level, under the one before.
    fn no_unique_in_a_cycle(&self) -> Result<(), Refusal> {
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut stack: Vec<usize> = self.on_cycles();
        while let Some(node) = stack.pop() {
            if seen.len() as u64 > MAX_WORK {
                return Err(too_intricate());
            }
            if seen.insert(node) {
                stack.extend(self.nodes[node].in_place.iter().map(|&(to, _)| to));
            }
        }
        // The nearest the root (nodes are numbered breadth first), so the refusal doesn't
        // depend on the walk's order.
        match seen.into_iter().find(|&node| self.unique(node)) {
            Some(node) => Err(Refusal::new(
                format!("{}/uniqueItems", self.nodes[node].pointer),
                "a uniqueItems in a $ref cycle that descends into the value: it would apply at \
                 every level, each time reading every value under it; apply it outside the cycle",
            )),
            None => Ok(()),
        }
    }

    /// The nodes on a cycle of any edges, in place or to a child (Tarjan's strongly connected
    /// components, iteratively).
    fn on_cycles(&self) -> Vec<usize> {
        let n = self.nodes.len();
        let edges = |node: usize| {
            let node = &self.nodes[node];
            node.in_place
                .iter()
                .map(|&(to, _)| to)
                .chain(node.children.iter().map(|&(to, _)| to))
                .collect::<Vec<_>>()
        };
        let mut index: Vec<Option<usize>> = vec![None; n];
        let mut low: Vec<usize> = vec![0; n];
        let mut on_stack: Vec<bool> = vec![false; n];
        let mut stack: Vec<usize> = Vec::new();
        let mut next = 0;
        let mut found = Vec::new();
        for start in 0..n {
            if index[start].is_some() {
                continue;
            }
            let mut calls: Vec<(usize, Vec<usize>, usize)> = vec![(start, edges(start), 0)];
            index[start] = Some(next);
            low[start] = next;
            next += 1;
            stack.push(start);
            on_stack[start] = true;
            while let Some((node, out, i)) = calls.last_mut() {
                let node = *node;
                if let Some(&to) = out.get(*i) {
                    *i += 1;
                    match index[to] {
                        None => {
                            index[to] = Some(next);
                            low[to] = next;
                            next += 1;
                            stack.push(to);
                            on_stack[to] = true;
                            calls.push((to, edges(to), 0));
                        }
                        Some(seen) if on_stack[to] => low[node] = low[node].min(seen),
                        Some(_) => {}
                    }
                    continue;
                }
                calls.pop();
                if let Some((parent, _, _)) = calls.last() {
                    low[*parent] = low[*parent].min(low[node]);
                }
                if Some(low[node]) == index[node] {
                    let mut component = Vec::new();
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        component.push(member);
                        if member == node {
                            break;
                        }
                    }
                    // No node has an edge to itself: a child is another subschema, and a $ref
                    // to itself is a cycle in place, refused before.
                    if component.len() > 1 {
                        found.extend(component);
                    }
                }
            }
        }
        found
    }

    /// The node at `pointer`, if the graph has one there.
    pub fn at(&self, pointer: &str) -> Option<usize> {
        self.by_pointer.get(pointer).copied()
    }

    /// Refuses a cycle of in-place edges, at the `$ref` that closes it.
    fn no_cycle_in_place(&self) -> Result<(), Refusal> {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            New,
            Open,
            Done,
        }
        let mut marks = vec![Mark::New; self.nodes.len()];
        for start in 0..self.nodes.len() {
            if marks[start] != Mark::New {
                continue;
            }
            // The path walked, each node with the index of its next in-place edge to try.
            let mut path: Vec<(usize, usize)> = vec![(start, 0)];
            marks[start] = Mark::Open;
            while let Some(&mut (node, ref mut next)) = path.last_mut() {
                let Some(&(to, _)) = self.nodes[node].in_place.get(*next) else {
                    marks[node] = Mark::Done;
                    path.pop();
                    continue;
                };
                *next += 1;
                match marks[to] {
                    Mark::Done => {}
                    Mark::New => {
                        marks[to] = Mark::Open;
                        path.push((to, 0));
                    }
                    Mark::Open => {
                        // The cycle runs from `to` along `path` back to it; name a `$ref` on it.
                        let from = path.iter().position(|&(n, _)| n == to).unwrap_or(0);
                        let culprit = path
                            .get(from..)
                            .unwrap_or_default()
                            .iter()
                            .find_map(|&(n, next)| {
                                let (_, keyword) =
                                    self.nodes[n].in_place.get(next.checked_sub(1)?)?;
                                (*keyword == "$ref").then_some(n)
                            })
                            .unwrap_or(node);
                        return Err(Refusal::new(
                            format!("{}/$ref", self.nodes[culprit].pointer),
                            "a $ref cycle that never moves to a child of the value: it would \
                             apply to the same value without end",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Walks the sets of subschemas a value can meet, refusing one past [`MAX_APPLICATIONS`].
    fn applications(&self) -> Result<(), Refusal> {
        let mut work: u64 = 0;
        // A place is the subschemas it enters by, and the `uniqueItems` on the arrays above it.
        type State = (Vec<(usize, u64)>, u64);
        let mut seen: HashSet<State> = HashSet::new();
        let mut queue: VecDeque<(State, String)> = VecDeque::new();
        let root = (vec![(0, 1)], 0);
        seen.insert(root.clone());
        queue.push_back((root, String::new()));
        while let Some(((entries, above), place)) = queue.pop_front() {
            let counts = self.in_place(&entries, &mut work)?;
            let unique = counts
                .iter()
                .filter(|&(&node, _)| self.unique(node))
                .fold(above, |sum, (_, &count)| sum.saturating_add(count))
                .min(MAX_UNIQUE + 1);
            if unique > MAX_UNIQUE {
                let place = if place.is_empty() {
                    "the value itself".to_owned()
                } else {
                    format!("a value at {place}")
                };
                return Err(Refusal::new(
                    "",
                    format!(
                        "{place} is under more than {MAX_UNIQUE} uniqueItems (on it and on the \
                         arrays it is in, each counted once per way it is reached): each reads \
                         every value under its array; check uniqueness at fewer levels"
                    ),
                ));
            }
            let total = counts.iter().fold(0u64, |sum, (&node, &count)| {
                sum.saturating_add(count.saturating_mul(self.nodes[node].weight))
            });
            if total > MAX_APPLICATIONS {
                let place = if place.is_empty() {
                    "the value itself".to_owned()
                } else {
                    format!("a value at {place}")
                };
                return Err(Refusal::new(
                    "",
                    format!(
                        "{place} meets {total} subschema applications (at most \
                         {MAX_APPLICATIONS}, each counted once per way it is reached): a $ref \
                         reached from several branches multiplies at each level; move what \
                         the branches share beside them"
                    ),
                ));
            }
            for (step, next) in self.steps(&counts, &mut work) {
                if work > MAX_WORK {
                    return Err(too_intricate());
                }
                let next = (next, unique);
                if seen.insert(next.clone()) {
                    queue.push_back((next, step.after(&place)));
                }
            }
        }
        Ok(())
    }

    /// Every node applied in place from `entries`, with how many ways it is reached.
    fn in_place(
        &self,
        entries: &[(usize, u64)],
        work: &mut u64,
    ) -> Result<BTreeMap<usize, u64>, Refusal> {
        // The nodes reached, in an order where each comes after every node with an edge to it:
        // the reverse of a depth-first finish order (the in-place edges have no cycle).
        let mut finished: Vec<usize> = Vec::new();
        let mut visited: HashSet<usize> = HashSet::new();
        for &(entry, _) in entries {
            if !visited.insert(entry) {
                continue;
            }
            let mut path: Vec<(usize, usize)> = vec![(entry, 0)];
            while let Some(&mut (node, ref mut next)) = path.last_mut() {
                *work += 1;
                match self.nodes[node].in_place.get(*next) {
                    Some(&(to, _)) => {
                        *next += 1;
                        if visited.insert(to) {
                            path.push((to, 0));
                        }
                    }
                    None => {
                        finished.push(node);
                        path.pop();
                    }
                }
            }
        }
        if *work > MAX_WORK {
            return Err(too_intricate());
        }
        let mut counts: BTreeMap<usize, u64> = BTreeMap::new();
        for &(entry, count) in entries {
            let c = counts.entry(entry).or_insert(0);
            *c = c.saturating_add(count);
        }
        for &node in finished.iter().rev() {
            let count = counts.get(&node).copied().unwrap_or(0);
            for &(to, _) in &self.nodes[node].in_place {
                let c = counts.entry(to).or_insert(0);
                // Capped just past the limit: anything over it is refused anyway.
                *c = c.saturating_add(count).min(MAX_APPLICATIONS + 1);
            }
        }
        Ok(counts)
    }

    /// The children a value can have, each with the entries its subschemas give it.
    fn steps(
        &self,
        counts: &BTreeMap<usize, u64>,
        work: &mut u64,
    ) -> Vec<(Step, Vec<(usize, u64)>)> {
        // Child edges by the name or index they take, and the rest, which take many.
        let mut named: BTreeMap<&str, Vec<(usize, u64)>> = BTreeMap::new();
        let mut indexed: BTreeMap<usize, Vec<(usize, u64)>> = BTreeMap::new();
        let mut wild: Vec<(usize, u64, &Child, &BTreeSet<String>)> = Vec::new();
        for (&node, &count) in counts {
            let n = &self.nodes[node];
            for (to, child) in &n.children {
                *work += 1;
                match child {
                    Child::Property(name) => named.entry(name).or_default().push((*to, count)),
                    Child::Item(i) => indexed.entry(*i).or_default().push((*to, count)),
                    _ => wild.push((*to, count, child, &n.properties)),
                }
            }
        }
        let prefix = indexed.keys().next_back().map_or(0, |last| last + 1);
        let mut out = Vec::new();
        let mut take = |step: Step, direct: &[(usize, u64)], work: &mut u64| {
            let mut next: BTreeMap<usize, u64> = BTreeMap::new();
            let mut add = |to: usize, count: u64| {
                let c = next.entry(to).or_insert(0);
                *c = c.saturating_add(count).min(MAX_APPLICATIONS + 1);
            };
            for &(to, count) in direct {
                add(to, count);
            }
            for &(to, count, child, properties) in &wild {
                if step.takes(child, properties) {
                    add(to, count);
                }
            }
            *work += (direct.len() + wild.len()) as u64;
            if !next.is_empty() {
                out.push((step, next.into_iter().collect()));
            }
        };
        for (name, direct) in &named {
            take(Step::Name((*name).to_owned()), direct, work);
        }
        take(Step::OtherName, &[], work);
        for i in 0..prefix {
            take(
                Step::Item(i),
                indexed.get(&i).map_or(&[][..], Vec::as_slice),
                work,
            );
        }
        take(Step::ItemPast(prefix), &[], work);
        take(Step::Key, &[], work);
        out
    }
}

fn too_intricate() -> Refusal {
    Refusal::new(
        "",
        "too intricate to bound what checking a value against it costs",
    )
}

/// A child a value can have, as the walk tells them apart.
#[derive(Debug)]
enum Step {
    Name(String),
    /// A member no `properties` among the subschemas names.
    OtherName,
    Item(usize),
    /// An item past every `prefixItems` among the subschemas.
    ItemPast(usize),
    /// A member's name, as `propertyNames` checks it.
    Key,
}

impl Step {
    /// Whether a child edge that takes more than one name or index (everything but `properties`
    /// and `prefixItems`, which the walk looks up directly) applies here; `properties` is what
    /// the edge's own subschema lists.
    fn takes(&self, child: &Child, properties: &BTreeSet<String>) -> bool {
        match (self, child) {
            (Step::Name(name), Child::AdditionalProperty) => !properties.contains(name),
            (Step::Name(_) | Step::OtherName, Child::PatternProperty)
            | (Step::OtherName, Child::AdditionalProperty)
            | (Step::Item(_) | Step::ItemPast(_), Child::Contains)
            | (Step::Key, Child::PropertyName) => true,
            (Step::Item(i), Child::ItemsFrom(from)) => i >= from,
            (Step::ItemPast(_), Child::ItemsFrom(_)) => true,
            _ => false,
        }
    }

    /// `place` with this step after it, as SPEC's paths are written.
    fn after(&self, place: &str) -> String {
        let dot = if place.is_empty() { "" } else { "." };
        match self {
            Step::Name(name) => format!("{place}{dot}{name}"),
            Step::OtherName => format!("{place}{dot}<any other member>"),
            Step::Item(i) => format!("{place}[{i}]"),
            Step::ItemPast(i) => format!("{place}[{i}+]"),
            Step::Key => format!("{place} (a member's name)"),
        }
    }
}

/// What checking a value against a subschema's own keywords may compare, beyond one step: the
/// members of an `enum` it can't look up by hash, a `const` container's nodes, and the names
/// `dependentRequired` lists. Each such node is compared at most once per value.
pub fn weight(value: &Value) -> u64 {
    let Value::Object(map) = value else {
        return 1;
    };
    let mut weight: u64 = 1;
    if let Some(Value::Array(members)) = map.get("enum") {
        // Only more than ten strings (and null) are looked up by hash, whatever the value: ten or
        // fewer are compared in turn, and an enum of integers is compared in turn for a number
        // that isn't an i64 (`2.0`, `1e2`).
        let hashed = members.len() > 10 && members.iter().all(|m| m.is_string() || m.is_null());
        if !hashed {
            weight = members
                .iter()
                .fold(weight, |w, m| w.saturating_add(nodes(m)));
        }
    }
    if let Some(constant) = map.get("const") {
        weight = weight.saturating_add(nodes(constant) - 1);
    }
    if let Some(Value::Object(lists)) = map.get("dependentRequired") {
        for names in lists.values() {
            let listed = names.as_array().map_or(0, Vec::len) as u64;
            weight = weight.saturating_add(1).saturating_add(listed);
        }
    }
    weight
}

/// How many JSON values `value` holds, itself included.
fn nodes(value: &Value) -> u64 {
    match value {
        Value::Array(items) => items.iter().fold(1, |n, v| n.saturating_add(nodes(v))),
        Value::Object(map) => map.values().fold(1, |n, v| n.saturating_add(nodes(v))),
        _ => 1,
    }
}

/// A reference's target within its own schema.
enum Fragment {
    /// A JSON pointer, as `serde_json::Value::pointer` takes it.
    Pointer(String),
    Anchor(String),
}

/// The target of a `$ref` that is a fragment (`#`, `#/$defs/a`, `#name`); `None` for anything
/// else, which [`super::compile`] has refused already.
fn fragment(reference: &str) -> Option<Fragment> {
    let rest = reference.strip_prefix('#')?;
    let decoded = percent_decode(rest)?;
    if decoded.is_empty() || decoded.starts_with('/') {
        Some(Fragment::Pointer(decoded))
    } else {
        Some(Fragment::Anchor(decoded))
    }
}

/// `%XX` escapes decoded, as a URI fragment's are; `None` if they don't make UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A JSON pointer token: `~` and `/` escaped.
pub fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn refused(schema: Value) -> Refusal {
        match check(&schema) {
            Err(refusal) => refusal,
            Ok(()) => panic!("accepted {schema}"),
        }
    }

    #[test]
    fn a_reference_follows_pointers_anchors_and_escapes() {
        let schema = json!({
            "$defs": {"a/b": {"$anchor": "x", "type": "string"}, "c d": {"$ref": "#x"}},
            "allOf": [{"$ref": "#/$defs/a~1b"}, {"$ref": "#/$defs/c%20d"}]
        });
        let graph = Graph::build(&schema).unwrap();
        let ab = graph.at("/$defs/a~1b").unwrap();
        let cd = graph.at("/$defs/c d").unwrap();
        let first = graph.at("/allOf/0").unwrap();
        assert_eq!(graph.nodes[first].in_place, vec![(ab, "$ref")]);
        assert_eq!(graph.nodes[cd].in_place, vec![(ab, "$ref")]);
        assert_eq!(check(&schema), Ok(()));
    }

    #[test]
    fn what_it_cant_follow_is_refused_at_its_place() {
        for (schema, at) in [
            (json!({"$ref": "#/$defs/missing"}), "/$ref"),
            (json!({"$ref": "#nowhere"}), "/$ref"),
            (
                json!({"properties": {"a": {"$id": "urn:x", "type": "string"}}}),
                "/properties/a/$id",
            ),
            (
                json!({"items": {"$dynamicRef": "#x"}}),
                "/items/$dynamicRef",
            ),
            (
                json!({"$defs": {"a": {"$dynamicAnchor": "x"}}}),
                "/$defs/a/$dynamicAnchor",
            ),
            (
                json!({"unevaluatedProperties": false}),
                "/unevaluatedProperties",
            ),
            (
                json!({"allOf": [{"unevaluatedItems": false}]}),
                "/allOf/0/unevaluatedItems",
            ),
            (json!({"dependencies": {"a": ["b"]}}), "/dependencies"),
            (json!({"additionalItems": false}), "/additionalItems"),
        ] {
            assert_eq!(refused(schema.clone()).at, at, "{schema}");
        }
        // A root $id is the schema's own.
        assert_eq!(
            check(&json!({"$id": "urn:bridge", "type": "object"})),
            Ok(())
        );
    }

    #[test]
    fn a_cycle_in_place_is_refused_at_its_reference() {
        let cycle = json!({"$defs": {
            "a": {"anyOf": [{"$ref": "#/$defs/b"}, {"type": "string"}]},
            "b": {"not": {"$ref": "#/$defs/a"}}
        }, "$ref": "#/$defs/a"});
        let r = refused(cycle);
        assert!(
            r.at == "/$defs/a/anyOf/0/$ref" || r.at == "/$defs/b/not/$ref",
            "{r:?}"
        );
        assert!(r.message.contains("cycle"), "{r:?}");
        assert_eq!(refused(json!({"$ref": "#"})).at, "/$ref");
        // A cycle through a child is a recursion over the value, and fine.
        let tree = json!({"properties": {"replies": {"items": {"$ref": "#"}}}});
        assert_eq!(check(&tree), Ok(()));
    }

    /// `allOf` of `n` copies of one reference: the root, `n` references and `n` times their
    /// target.
    fn applications(n: usize) -> Value {
        json!({"$defs": {"d": {"type": "number"}},
               "allOf": vec![json!({"$ref": "#/$defs/d"}); n]})
    }

    #[test]
    fn sixty_four_applications_are_accepted_and_sixty_five_refused() {
        // 1 + 2n: n = 31 makes 63, plus one more subschema beside makes 64.
        let mut at_limit = applications(31);
        at_limit["not"] = json!({"type": "null"});
        assert_eq!(check(&at_limit), Ok(()));
        at_limit["if"] = json!(true);
        let r = refused(at_limit);
        assert!(r.message.contains("the value itself meets 65"), "{r:?}");
    }

    #[test]
    fn applications_count_each_way_a_subschema_is_reached() {
        // The chain a_i = anyOf[a_i+1, a_i+1]: 2^i ways to a_i.
        let chain = |n: usize| {
            let mut defs = serde_json::Map::new();
            for i in 0..n {
                let next = json!({"$ref": format!("#/$defs/a{}", i + 1)});
                defs.insert(format!("a{i}"), json!({"anyOf": [next.clone(), next]}));
            }
            defs.insert(format!("a{n}"), json!({"type": "number"}));
            json!({"$defs": defs, "$ref": "#/$defs/a0"})
        };
        // The root, a_0, then per level 2^i a_i's references and 2^(i+1) of the next: 1 + 3·(2^n
        // − 1) + 2^n.
        assert_eq!(check(&chain(4)), Ok(()));
        assert!(
            refused(chain(5))
                .message
                .starts_with("the value itself meets 126")
        );
        assert!(
            refused(chain(30))
                .message
                .starts_with("the value itself meets")
        );
    }

    #[test]
    fn a_reference_shared_by_branches_multiplies_down_the_value() {
        // Each kind recurses: c is reached twice per level.
        let inside = json!({"$defs": {"c": {"anyOf": [
            {"properties": {"kind": {"const": "text"}, "replies": {"items": {"$ref": "#/$defs/c"}}}},
            {"properties": {"kind": {"const": "image"}, "replies": {"items": {"$ref": "#/$defs/c"}}}}
        ]}}, "$ref": "#/$defs/c"});
        let r = refused(inside);
        assert!(r.message.starts_with("a value at replies[0+]"), "{r:?}");
        assert!(r.message.contains("multiplies at each level"), "{r:?}");
        // The same tree with what the kinds share beside them.
        let beside = json!({"$defs": {"c": {
            "properties": {"replies": {"items": {"$ref": "#/$defs/c"}}},
            "anyOf": [
                {"properties": {"kind": {"const": "text"}, "text": {"type": "string"}}},
                {"properties": {"kind": {"const": "image"}, "url": {"type": "string"}}}
            ]
        }}, "$ref": "#/$defs/c"});
        assert_eq!(check(&beside), Ok(()));
    }

    #[test]
    fn unique_items_count_on_a_value_and_the_arrays_around_it() {
        let unique = json!({"uniqueItems": true});
        // On one value.
        let flat = |n: usize| json!({"allOf": vec![unique.clone(); n]});
        assert_eq!(check(&flat(4)), Ok(()));
        let r = refused(flat(5));
        assert!(
            r.message
                .starts_with("the value itself is under more than 4 uniqueItems"),
            "{r:?}"
        );
        assert!(
            refused(flat(63))
                .message
                .contains("check uniqueness at fewer levels")
        );
        // `false` asks nothing.
        assert_eq!(
            check(&json!({"allOf": vec![json!({"uniqueItems": false}); 63]})),
            Ok(())
        );
        // On arrays inside arrays: each one's hash reads the arrays under it.
        let nested = |n: usize| {
            (0..n).fold(
                json!({}),
                |inner, _| json!({"uniqueItems": true, "items": inner}),
            )
        };
        assert_eq!(check(&nested(4)), Ok(()));
        let r = refused(nested(5));
        assert!(
            r.message
                .starts_with("a value at [0+][0+][0+][0+] is under more than 4"),
            "{r:?}"
        );
        // Each way it is reached counts.
        let twice = json!({"$defs": {"u": {"uniqueItems": true}},
            "items": {"allOf": [{"$ref": "#/$defs/u"}, {"$ref": "#/$defs/u"}]},
            "allOf": [{"$ref": "#/$defs/u"}, {"$ref": "#/$defs/u"}]});
        assert_eq!(check(&twice), Ok(()));
        let mut thrice = twice.clone();
        thrice["uniqueItems"] = json!(true);
        assert!(
            refused(thrice)
                .message
                .starts_with("a value at [0+] is under more than 4")
        );
        // Side by side they don't add up: a tree with a list of unique tags at each level.
        let tree = json!({"$defs": {"t": {"properties": {
            "tags": {"uniqueItems": true, "items": {"type": "string"}},
            "kids": {"items": {"$ref": "#/$defs/t"}}}}}, "$ref": "#/$defs/t"});
        assert_eq!(check(&tree), Ok(()));
    }

    #[test]
    fn a_unique_items_in_a_descending_cycle_is_refused_at_it() {
        let unique = json!({"uniqueItems": true});
        let deep = json!({"$defs": {"n": {"allOf": vec![unique; 2],
            "items": {"$ref": "#/$defs/n"}}}, "$ref": "#/$defs/n"});
        let r = refused(deep);
        assert!(r.at.starts_with("/$defs/n/allOf/"), "{r:?}");
        assert!(r.at.ends_with("/uniqueItems"), "{r:?}");
        assert!(r.message.contains("cycle that descends"), "{r:?}");
        let itself = json!({"uniqueItems": true, "items": {"$ref": "#"}});
        assert_eq!(refused(itself).at, "/uniqueItems");
        // Through a child, then in place.
        let through = json!({"$defs": {"a": {"items": {"$ref": "#/$defs/b"}},
            "b": {"uniqueItems": true, "allOf": [{"$ref": "#/$defs/a"}]}}, "$ref": "#/$defs/a"});
        assert_eq!(refused(through).at, "/$defs/b/uniqueItems");
        // On a step of a cycle of three children: the cycle is found whole, not in pieces.
        let three = json!({"$defs": {"n": {"items": {"uniqueItems": true,
            "items": {"items": {"$ref": "#/$defs/n"}}}}}, "$ref": "#/$defs/n"});
        assert_eq!(refused(three).at, "/$defs/n/items/uniqueItems");
    }

    #[test]
    fn children_are_told_apart() {
        // 40 applications under each of two names is fine; under one name, 80 isn't.
        let forty = json!({"allOf": vec![json!(true); 39]});
        let apart = json!({"properties": {"a": forty, "b": forty}});
        assert_eq!(check(&apart), Ok(()));
        let together = json!({"properties": {"a": forty}, "allOf": [{"properties": {"a": forty}}]});
        assert!(
            refused(together)
                .message
                .starts_with("a value at a meets 80")
        );
        // additionalProperties applies to the names its properties don't list.
        let other = json!({"properties": {"a": forty}, "additionalProperties": forty});
        assert_eq!(check(&other), Ok(()));
        // prefixItems and items.
        let items = json!({"prefixItems": [forty], "items": forty});
        assert_eq!(check(&items), Ok(()));
        let contains = json!({"prefixItems": [forty], "contains": forty});
        assert!(
            refused(contains)
                .message
                .starts_with("a value at [0] meets 80")
        );
    }

    #[test]
    fn a_subschema_weighs_what_it_compares() {
        let strings: Vec<Value> = (0..11).map(|i| json!(format!("s{i}"))).collect();
        assert_eq!(weight(&json!({"enum": strings})), 1);
        assert_eq!(weight(&json!({"enum": ["a", "b", null]})), 4);
        assert_eq!(weight(&json!({"enum": [1, 2, null]})), 4);
        // The enum of integers a number that isn't an i64 compares member by member.
        let integers = json!({"items": {"enum": (0..100_000).collect::<Vec<_>>()}});
        let why = refused(integers).message;
        assert!(why.starts_with("a value at [0+] meets 100001 "), "{why}");
        assert_eq!(weight(&json!({"enum": [1.5, "a"]})), 3);
        assert_eq!(weight(&json!({"enum": [{"a": [1, 2]}]})), 5);
        assert_eq!(weight(&json!({"const": "x"})), 1);
        assert_eq!(weight(&json!({"const": {"a": 1, "b": [1]}})), 4);
        assert_eq!(
            weight(&json!({"dependentRequired": {"a": ["b", "c"], "d": []}})),
            5
        );
        let heavy =
            json!({"items": {"enum": (0..64).map(|i| json!({"k": i})).collect::<Vec<_>>()}});
        assert!(
            refused(heavy)
                .message
                .starts_with("a value at [0+] meets 129")
        );
    }

    #[test]
    fn the_walk_itself_is_bounded() {
        // A schema whose sets keep changing: each property leads to a different combination.
        let mut props = serde_json::Map::new();
        for i in 0..3000 {
            props.insert(
                format!("p{i}"),
                json!({"properties": {"q": {"$ref": format!("#/$defs/d{}", i % 7)}}}),
            );
        }
        let defs: serde_json::Map<String, Value> = (0..7)
            .map(|i| (format!("d{i}"), json!({"type": "string"})))
            .collect();
        assert_eq!(check(&json!({"$defs": defs, "properties": props})), Ok(()));
    }
}
