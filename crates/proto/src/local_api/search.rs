//! `search.query`: the command palette and its full results view (plan §4 M5).
//!
//! Search is local: it reads what the daemon holds, and never asks a bridge or sends anything.
//! Every word of the query must match, case-insensitively, as in `events.search`.
//!
//! - **Workstreams**: by title and by their links' refs. The ones that need you first, then the
//!   newest.
//! - **Decisions**: every proposal, decided ones too ("what did I approve on PAY-42"), by its
//!   workstream's title, its place's label, its actor's names, its gist's strings and its
//!   target's ref. The Inbox's
//!   first (needs you, then the newest), then the rest, newest first. A decided one's state
//!   says what became of it.
//! - **Events**: as `events.search`, newest first, each event's text cut to
//!   [`MAX_SNIPPET_CHARS`] around its first match.
//! - **People**: actors the daemon has seen, by name or display name, one per bridge and actor
//!   id, the last seen first.
//! - **Refs**: only refs the daemon holds (objects, links, events' subjects and refs), never
//!   guessed. A word matches a ref when it is the ref's id, or the id's end after a character
//!   that isn't a letter or digit: `pay-42` matches `jira:issue:PAY-42`, `!118` matches
//!   `gitlab:mr:pay/api!118`. Those in a workstream first.
//!
//! **The bold.** Each hit's `matched` is what matched, as the source writes it ("PAY-42" for
//! "pay-42"). The app bolds every place each occurs, case-insensitively, in the line it draws:
//! most of those lines are the app's own wording ("Move PAY-42 to In Review"), which no range
//! from the daemon could point into.
//!
//! The commands the app has without asking (Focus for 2 h, New workstream, Add bridge, Go to…)
//! and "Ask about …" need no call.

use serde::{Deserialize, Serialize};

use crate::error::Problem;
use crate::events::Actor;
use crate::ids::{BridgeId, Link, Ref};
use crate::time::Timestamp;

use super::bounds::{MAX_LINK_BYTES, too_long};
use super::events::FoundEvent;
use super::ids::Cursor;
use super::proposals::{ProposalBrief, done, page_limit};
use super::workstreams::{LinkRevision, WorkstreamHead, WorkstreamLink, WorkstreamTitle};

/// A query, in characters.
pub const MAX_QUERY_CHARS: usize = 200;
/// The palette's hits per section unless asked for another number, and the most it gives.
pub const SECTION_LIMIT: u32 = 5;
pub const MAX_SECTION_LIMIT: u32 = 20;
/// An event's text in a hit, in characters, "…" included at each end cut.
pub const MAX_SNIPPET_CHARS: usize = 300;
/// What a hit says matched: at most this many pieces.
pub const MAX_MATCHED: usize = 20;
/// The palette's answer after [`SearchHits::fit`], as compact JSON.
pub const MAX_SEARCH_BYTES: usize = 1024 * 1024;

/// The palette's sections, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Workstreams,
    Decisions,
    Events,
    People,
    Refs,
}

/// `search.query`. Without a `section`, the palette: each section's first hits. With one, the
/// full results view: that section, a page at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    /// At least one word, at most [`MAX_QUERY_CHARS`] characters except for
    /// [`Self::exact_url`] in an explicit Refs search.
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<Section>,
    /// Only what this bridge holds or did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeId>,
    /// Only what happened at or after this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Timestamp>,
    /// Only what happened before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Timestamp>,
    /// The next page of `section`; only with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Cursor>,
    /// See [`SearchQuery::limit`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// A single literal web URL eligible for local matching. No user info,
/// ambiguous slashes, whitespace or hidden characters. Never dereferenced.
pub fn picker_url(text: &str) -> Option<&str> {
    if text.len() > MAX_LINK_BYTES
        || text.contains('\\')
        || text.chars().any(crate::text::is_escaped)
    {
        return None;
    }
    Link::try_from(text).ok()?.web()?;
    let authority = text.split_once("://")?.1.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    let host = if authority.ends_with(']') {
        authority
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        port.parse::<u16>().ok()?;
        host
    } else {
        authority
    };
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>().ok()?;
    } else if host.is_empty() || host.contains(['[', ']', ':', '%']) {
        return None;
    }
    Some(text)
}

impl SearchQuery {
    /// The links picker can paste one absolute HTTP(S) URL up to [`MAX_LINK_BYTES`].
    /// Match it literally against current local subjects. Return each matching
    /// bridge and ref separately. Never follow the link or choose among matches.
    pub fn exact_url(&self) -> Option<&str> {
        if self.section == Some(Section::Refs) {
            picker_url(&self.text)
        } else {
            None
        }
    }

    /// Hits per section in the palette (1 to [`MAX_SECTION_LIMIT`], [`SECTION_LIMIT`] when
    /// `None`), or a page's size with a `section` ([`page_limit`]).
    pub fn limit(&self) -> u32 {
        match self.section {
            None => self
                .limit
                .unwrap_or(SECTION_LIMIT)
                .clamp(1, MAX_SECTION_LIMIT),
            Some(_) => page_limit(self.limit),
        }
    }

    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if self.section == Some(Section::Refs)
            && self
                .text
                .split_once("://")
                .is_some_and(|(scheme, _)| !scheme.contains(':'))
        {
            if self.exact_url().is_none() {
                problems.push(Problem::new(
                    "text",
                    "expected one bounded HTTP or HTTPS URL without credentials",
                ));
            }
        } else {
            too_long(&mut problems, "text", &self.text, MAX_QUERY_CHARS);
        }
        if self.text.split_whitespace().next().is_none() {
            problems.push(Problem::new("text", "at least one word"));
        }
        if self.before.is_some() && self.section.is_none() {
            problems.push(Problem::new("before", "only with a section"));
        }
        if let (Some(from), Some(to)) = (self.from, self.to)
            && to <= from
        {
            problems.push(Problem::new("to", "after from"));
        }
        done(problems)
    }
}

/// A hit, and what of it matched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hit<T> {
    pub item: T,
    /// What matched, as the source writes it; at most [`MAX_MATCHED`], each within
    /// [`MAX_LABEL_CHARS`](super::bounds::MAX_LABEL_CHARS).
    pub matched: Vec<String>,
}

/// Someone the daemon has seen: "Dana Kim".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonHit {
    pub bridge: BridgeId,
    pub actor: Actor,
    pub last_seen: Timestamp,
    pub matched: Vec<String>,
}

/// A ref the daemon holds, with what its commands need: "Open PAY-42 in Jira" its link and its
/// bridge's name; "Watch PAY-42 for status changes" a workstream for `workstreams.watch` to put
/// the watch in (none: the app doesn't offer it), with the event kinds its bridge's hello
/// declares.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefHit {
    #[serde(rename = "ref")]
    pub r#ref: Ref,
    pub bridge: BridgeId,
    /// Present in explicit Refs searches for a selectable live subject. A mention or retained object alone
    /// cannot establish the owner of a workstream link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_revision: Option<LinkRevision>,
    /// The object's title, as the source gives it: "PAY-42 Refund rounding".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Link>,
    /// The workstream it is linked to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream: Option<WorkstreamTitle>,
    pub matched: Vec<String>,
}

impl RefHit {
    /// Copy a selection for `workstreams.create` without inferring ownership.
    pub fn workstream_link(&self) -> Option<WorkstreamLink> {
        Some(WorkstreamLink {
            bridge: self.bridge.clone(),
            r#ref: self.r#ref.clone(),
            revision: self.link_revision.clone()?,
        })
    }
}

/// `search.query`'s answer: each section in its order. Without a section asked for, each holds
/// at most the limit; with one, only that one is filled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchHits {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workstreams: Vec<Hit<WorkstreamHead>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<Hit<ProposalBrief>>,
    /// Without `raw`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Hit<FoundEvent>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<PersonHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<RefHit>,
    /// The sections with more hits than given: the limit, or the bounds, stopped them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<Section>,
    /// For a section page with more results, the daemon builds this cursor from the last
    /// hit retained by [`SearchHits::fit`]. The next page starts immediately after that hit
    /// so it includes any hits left out to meet the byte limit. Allow room for the cursor
    /// in the page budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(query: &SearchQuery) -> Vec<String> {
        query
            .check()
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    fn query(text: &str) -> SearchQuery {
        SearchQuery {
            text: text.into(),
            ..SearchQuery::default()
        }
    }

    #[test]
    fn a_query_is_a_word_or_more_within_its_bound() {
        assert_eq!(paths(&query("pay-42")), [] as [&str; 0]);
        assert_eq!(paths(&query(&"é".repeat(MAX_QUERY_CHARS))), [] as [&str; 0]);
        assert_eq!(paths(&query(&"é".repeat(MAX_QUERY_CHARS + 1))), ["text"]);
        assert_eq!(paths(&query("")), ["text"]);
        assert_eq!(paths(&query(" \t\n")), ["text"]);
    }

    #[test]
    fn a_page_is_of_a_section_and_its_range_runs_forward() {
        let cursor: Cursor = "c1".parse().unwrap();
        let mut q = query("pay-42");
        q.before = Some(cursor.clone());
        assert_eq!(paths(&q), ["before"]);
        q.section = Some(Section::Events);
        assert_eq!(paths(&q), [] as [&str; 0]);
        let at = |t: &str| t.parse::<Timestamp>().ok();
        q.from = at("2026-12-15T09:00:00Z");
        q.to = q.from;
        assert_eq!(paths(&q), ["to"]);
        q.to = at("2026-12-15T09:00:01Z");
        assert_eq!(paths(&q), [] as [&str; 0]);
    }

    #[test]
    fn the_palette_takes_one_to_twenty_a_section_and_a_page_its_own() {
        let mut q = query("pay-42");
        assert_eq!(q.limit(), SECTION_LIMIT);
        for (asked, given) in [(0, 1), (1, 1), (20, 20), (21, 20), (u32::MAX, 20)] {
            q.limit = Some(asked);
            assert_eq!(q.limit(), given, "{asked}");
        }
        q.section = Some(Section::Decisions);
        for asked in [None, Some(0), Some(500)] {
            q.limit = asked;
            assert_eq!(q.limit(), page_limit(asked));
        }
    }
}
