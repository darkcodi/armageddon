//! What a confirmation of the drafts would do, and how its button says that.
use super::*;

/// What a confirmation would do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::live) struct Plan {
    create: usize,
    /// How many events each workstream gets.
    add: BTreeMap<Id, usize>,
    /// How many events leave each workstream.
    moves: BTreeMap<Id, usize>,
    rules: usize,
    changed_rules: usize,
}

impl Plan {
    pub(in crate::live) fn of(d: &Discovery) -> Self {
        let mut plan = Self::default();
        for draft in d.drafts.iter().filter(|d| d.selected) {
            let rows = draft.evidence.iter().filter(|row| row.included);
            let target = match draft.goal {
                Goal::Stream(id) => {
                    let new = rows.clone().filter(|row| !row.links.contains(&id));
                    let new = new.count();
                    if new > 0 {
                        *plan.add.entry(id).or_default() += new;
                    }
                    Some(id)
                }
                _ => {
                    plan.create += 1;
                    None
                }
            };
            for row in rows.filter(|row| row.moves) {
                for from in row.links.iter().filter(|id| Some(**id) != target) {
                    *plan.moves.entry(*from).or_default() += 1;
                }
            }
        }
        for rule in d.rules.iter().filter(|r| r.selected) {
            match rule.guideline {
                Some(_) => plan.changed_rules += 1,
                None => plan.rules += 1,
            }
        }
        plan
    }
    pub(in crate::live) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    /// Whether one button can't say all of it.
    pub(super) fn is_mixed(&self) -> bool {
        let rules = self.rules + self.changed_rules;
        !self.moves.is_empty()
            || !self.add.is_empty() && self.create + rules > 0
            || self.create > 0 && self.changed_rules > 0
    }
    pub(in crate::live) fn button(&self) -> String {
        if self.is_empty() {
            return "Finish without saving".into();
        }
        if self.is_mixed() {
            return "Apply selected changes".into();
        }
        if !self.add.is_empty() {
            let events = self.add.values().sum();
            let to = match self.add.len() {
                1 => String::new(),
                n => format!(" to {n} workstreams"),
            };
            return format!("Add {}{to}", number(events, "event"));
        }
        let rules = self.rules + self.changed_rules;
        match (self.create, rules) {
            (0, rules) => format!("Save {}", number(rules, "guideline")),
            (n, 0) => format!("Create {}", number(n, "workstream")),
            (n, rules) => format!(
                "Create {} and {}",
                number(n, "workstream"),
                number(rules, "guideline")
            ),
        }
    }
    /// Each thing that it does, if the button can't say them all.
    pub(in crate::live) fn steps(&self, s: &State) -> Vec<String> {
        if !self.is_mixed() {
            return vec![];
        }
        let mut steps = vec![];
        if self.create > 0 {
            steps.push(format!("Create {}", number(self.create, "workstream")));
        }
        let mut each = |what: &str, to: &str, all: &BTreeMap<Id, usize>| {
            if all.len() > 3 {
                let events = number(all.values().sum(), "event");
                let streams = number(all.len(), "workstream");
                steps.push(format!("{what} {events} {to} {streams}"));
                return;
            }
            for (id, n) in all {
                let events = number(*n, "event");
                let name = event::line(name(s, *id), 48);
                steps.push(format!("{what} {events} {to} {name}"));
            }
        };
        each("Add", "to", &self.add);
        each("Move", "out of", &self.moves);
        if self.rules > 0 {
            steps.push(format!("Save {}", number(self.rules, "new guideline")));
        }
        if self.changed_rules > 0 {
            steps.push(format!(
                "Change {}",
                number(self.changed_rules, "guideline")
            ));
        }
        steps
    }
}
