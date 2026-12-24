//! Which stored events belong together. A search follows what they name from a clue on, and
//! discovery groups the person's own work. Both only read events that they are given: no service,
//! no model, and nothing is changed.
//!
//! A match is `sure` when an event names an item of the group, is named by one, or is in the same
//! thread, issue or merge request. Words, people and dates only make it possible. Providers' texts
//! are data here: a text can name an item, and that is all that it can do.
//!
//! The same events give the same answer, in the same order, however they were ordered.
use crate::domain::{Event, Id};
use std::time::Duration;

mod clue;
mod find;
mod graph;
mod groups;
mod refs;
mod summary;
#[cfg(test)]
mod tests;

pub use {
    clue::Clue,
    find::{Found, find},
    groups::{Group, groups},
    summary::{counts, timeline},
};

/// How far a search goes. What it leaves out because of them, it says in `cut`.
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    /// The workstream that the search is for. It starts from the events that this has, doesn't
    /// list them again, and leaves alone what the person took out of it.
    pub stream: Option<Id>,
    /// The most sure matches of a search, or events of one group.
    pub events: usize,
    /// The most matches that are only possible.
    pub possible: usize,
    /// The most items that a search goes through: threads, issues, merge requests…
    pub items: usize,
    /// How many references in a row are followed.
    pub depth: usize,
    /// An item that more others name says nothing about them, so it isn't followed.
    pub hub: usize,
    /// The most groups.
    pub groups: usize,
    /// The longest that it may take. The others are reached long before.
    pub time: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            stream: None,
            events: 300,
            possible: 30,
            items: 300,
            depth: 4,
            hub: 20,
            groups: 40,
            time: Duration::from_secs(10),
        }
    }
}

/// Whether an event can be offered for a workstream: it is still there, isn't linked to it yet,
/// and the person hasn't taken it out.
pub fn is_new_to(e: &Event, stream: Id) -> bool {
    !crate::event::gone(e) && !e.links.contains(&stream) && !e.removed_links.contains(&stream)
}
