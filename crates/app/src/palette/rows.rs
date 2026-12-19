//! Labels are for reading. Routing uses only structured identities supplied
//! by the daemon, even when several rows have exactly the same label.
use super::*;
use armageddon_proto::local_api::{What, WorkstreamId};

#[derive(Clone)]
pub(super) enum Target {
    Go(Place),
    NewWorkstream,
    Add,
    Focus(focus::State),
    More,
    Stream(WorkstreamId),
    Decision(Box<ProposalBrief>),
    Detail,
    Web(String),
    Watch(Box<RefHit>),
}

pub(super) enum Glyph {
    Icon(&'static str),
    Source(String),
    Stream(crate::model::WorkstreamState),
}

pub(super) struct Item {
    pub target: Target,
    pub section: Option<Section>,
    pub glyph: Glyph,
    pub title: String,
    pub end: String,
    pub excerpt: Option<usize>,
    pub matched: Vec<String>,
    pub detail: String,
    pub link: Option<String>,
    pub event: Option<(BridgeId, armageddon_proto::EventId)>,
    pub key: String,
}

impl Item {
    fn new(target: Target, icon: &'static str, title: impl Into<String>) -> Self {
        Self {
            target,
            section: None,
            glyph: Glyph::Icon(icon),
            title: title.into(),
            end: String::new(),
            excerpt: None,
            matched: vec![],
            detail: String::new(),
            link: None,
            event: None,
            key: String::new(),
        }
    }
    pub fn more() -> Self {
        Self::new(Target::More, "chevron-down", "Show more")
    }
}

pub(super) fn supports_watch(b: &Bridge) -> bool {
    b.enabled
        && b.hello.as_ref().is_some_and(|h| {
            h.event_kinds
                .iter()
                .any(|k| k.as_str() == "ticket.transitioned")
        })
}

fn web(link: &armageddon_proto::Link) -> Option<&str> {
    let url = link.web()?;
    let (_, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.contains('@') && !url.contains('\\') && visible(url) == url).then_some(url)
}

fn status(h: &WorkstreamHead) -> crate::model::WorkstreamState {
    use crate::model::WorkstreamState as S;
    use armageddon_proto::local_api::workstreams::WorkstreamState as W;
    match h.state {
        W::Archived | W::Done => S::Done,
        _ if h.needs_you > 0 => S::NeedsYou,
        W::Next => S::Next,
        W::Doing => S::Working,
        W::Waiting => S::Waiting,
    }
}

fn time(at: armageddon_proto::Timestamp, cx: &App) -> String {
    crate::clock::when(at.into(), Clock::current(cx), &jiff::tz::TimeZone::system())
}

impl Palette {
    pub(super) fn commands(&mut self) {
        if self.filters.section.is_some() {
            return;
        }
        let mut commands = vec![
            Item::new(Target::Go(Place::Inbox), "inbox", "Go to Inbox"),
            Item::new(Target::Go(Place::Agents), "terminal", "Go to Agents"),
            Item::new(
                Target::Go(Place::Activity),
                "rotate-ccw-clock",
                "Go to Activity",
            ),
            Item::new(
                Target::Go(Place::Workstreams),
                "list-checks",
                "Go to Workstreams",
            ),
        ];
        if self.source.create {
            commands.push(Item::new(Target::NewWorkstream, "plus", "New workstream"));
        }
        if self.source.decide {
            commands.push(Item::new(Target::Add, "plus", "Add bridge"));
        }
        if let Some((state, label)) = self.source.focus {
            commands.push(Item::new(Target::Focus(state), "moon", label));
        }
        self.items.extend(commands.into_iter().filter(|i| {
            let label = i.title.to_lowercase();
            self.text
                .split_whitespace()
                .all(|t| label.contains(&t.to_lowercase()))
        }));
    }

    fn push_hit(&mut self, section: Section, key: String, matched: Vec<String>, mut item: Item) {
        if self.filters.section.is_some_and(|s| s != section)
            || self
                .items
                .iter()
                .any(|r| r.section == Some(section) && r.key == key)
        {
            return;
        }
        item.key = key;
        item.section = Some(section);
        item.matched = matched;
        self.items.push(item)
    }

    pub(super) fn populate(&mut self, hits: SearchHits, bridges: &[Bridge], cx: &App) {
        use Section::*;
        let start = self.items.len();
        for hit in hits.workstreams {
            let h = hit.item;
            let mut row = Item::new(Target::Stream(h.id.clone()), "circle", visible(&h.title));
            row.end = crate::workstreams::state_label(&h).into();
            row.glyph = Glyph::Stream(status(&h));
            self.push_hit(Workstreams, h.id.to_string(), hit.matched, row);
        }
        for hit in hits.decisions {
            let p = hit.item;
            let (glyph, source) = match &p.what {
                What::Action(a) => (
                    if a.kind.as_str() == "message.reply" {
                        "reply"
                    } else {
                        "arrow-right"
                    },
                    words::name(&a.bridge, bridges),
                ),
                What::Suggestion(_) => ("arrow-right", "Suggestion".into()),
            };
            let place = match &p.what {
                What::Action(a) if a.kind.as_str() == "ticket.transition" => visible(&source),
                _ => p
                    .place
                    .as_ref()
                    .map_or_else(|| visible(&source), |l| visible(&l.label)),
            };
            let mut row = Item::new(
                Target::Decision(Box::new(p.clone())),
                glyph,
                visible(&list::row_title(&p, bridges)),
            );
            let state = list::state_words(p.state.name());
            row.end = if p.needs_you {
                place.clone()
            } else {
                state.into()
            };
            row.detail = format!("{state} · {place}\n{}", p.id);
            self.push_hit(Decisions, p.id.to_string(), hit.matched, row);
        }
        for hit in hits.events {
            let found = hit.item;
            let e = found.event;
            let who = e
                .actor
                .as_ref()
                .filter(|_| e.kind.as_str().starts_with("message."))
                .map(|a| a.display_name.as_deref().unwrap_or(&a.name))
                .unwrap_or(e.subject.key());
            let snippet = e
                .text
                .as_ref()
                .map(|s| s.as_str())
                .or(e.title.as_deref())
                .unwrap_or(e.kind.as_str());
            let body = if e.deleted {
                "Deleted".to_string()
            } else {
                visible(snippet)
            };
            let who = visible(who);
            let mut row = Item::new(Target::Detail, "file-text", format!("{who}  {body}"));
            row.excerpt = Some(who.len());
            row.glyph = Glyph::Source(words::name(&found.bridge, bridges));
            row.end = time(e.occurred_at, cx);
            row.detail = format!(
                "{} · {} · revision {}\n{}\n{}\n{}",
                found.bridge,
                visible(e.id.as_str()),
                found.revision,
                visible(e.subject.as_str()),
                row.end,
                if e.truncated {
                    "Partial excerpt"
                } else {
                    "Search excerpt"
                }
            );
            if !e.deleted {
                row.link = e.url.as_ref().and_then(web).map(str::to_owned);
            }
            row.event = Some((found.bridge.clone(), e.id.clone()));
            self.push_hit(
                Events,
                format!("{}:{}", found.bridge, e.id),
                hit.matched,
                row,
            );
        }
        for person in hits.people {
            let a = person.actor;
            let mut row = Item::new(
                Target::Detail,
                "user",
                visible(a.display_name.as_deref().unwrap_or(&a.name)),
            );
            row.end = visible(&words::name(&person.bridge, bridges));
            row.detail = format!(
                "{} · {}\n{}\nLast seen {}",
                person.bridge,
                visible(a.id.as_str()),
                visible(&a.name),
                time(person.last_seen, cx)
            );
            self.push_hit(
                People,
                format!("{}:{}", person.bridge, a.id),
                person.matched,
                row,
            );
        }
        let mut commands = vec![];
        for hit in &hits.refs {
            let bridge = bridges.iter().find(|b| b.id == hit.bridge);
            let name = visible(&words::name(&hit.bridge, bridges));
            let key = visible(hit.r#ref.key());
            let url = hit.link.as_ref().and_then(web);
            let mut row = Item::new(
                Target::Detail,
                "hash",
                visible(hit.title.as_deref().unwrap_or(hit.r#ref.as_str())),
            );
            row.end = name.clone();
            row.detail = format!("{} · {}", hit.bridge, visible(hit.r#ref.as_str()));
            row.link = url.map(str::to_owned);
            if let Some(ws) = &hit.workstream {
                row.detail
                    .push_str(&format!("\nLinked to {}", visible(&ws.title)));
                row.target = Target::Stream(ws.id.clone());
            }
            let ambiguous = hits.refs.iter().any(|other| {
                (other.bridge != hit.bridge || other.r#ref != hit.r#ref)
                    && other.r#ref.key() == hit.r#ref.key()
            });
            let key = if ambiguous {
                format!("{key} ({})", hit.bridge)
            } else {
                key
            };
            let mut has_command = false;
            if self.filters.section.is_none() {
                if let Some(url) = url {
                    let mut cmd = Item::new(
                        Target::Web(url.into()),
                        "external-link",
                        format!("Open {key} in {name}"),
                    );
                    cmd.matched = hit.matched.clone();
                    commands.push(cmd);
                    has_command = true;
                }
                if hit.workstream.is_some()
                    && self.source.operate
                    && self.source.bridges().any(|id| id == &hit.bridge)
                    && bridge.is_some_and(|b| {
                        supports_watch(b)
                            && b.hello
                                .as_ref()
                                .is_some_and(|h| h.system.as_str() == hit.r#ref.system())
                    })
                    && matches!(hit.r#ref.ref_type(), "issue" | "ticket")
                {
                    let mut cmd = Item::new(
                        Target::Watch(Box::new(hit.clone())),
                        "eye",
                        format!("Watch {key} for status changes"),
                    );
                    cmd.matched = hit.matched.clone();
                    commands.push(cmd);
                    has_command = true;
                }
            }
            if !has_command {
                self.push_hit(
                    Refs,
                    format!("{}:{}", hit.bridge, hit.r#ref),
                    hit.matched.clone(),
                    row,
                );
            }
        }
        if self.items.len() > start {
            self.selected = Some(start);
            if start > 0 {
                self.scroll.scroll_to_item(start);
            }
        }
        self.items.extend(commands);
        self.commands();
        if self.filters.section.is_some() && hits.next != self.next {
            self.next = hits.next;
            if self.next.is_some() {
                self.items.push(Item::more());
            }
        } else {
            self.next = None;
        }
        if self.items.is_empty() {
            self.message = Some("No results.");
        }
    }
}
