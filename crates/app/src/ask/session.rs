use super::*;
use armageddon_proto::local_api::agents::transcript::Entry;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Read {
    pub origin: Option<crate::inbox::card::Investigation>,
    pub connection: Option<u64>,
    pub session: Option<SessionId>,
    pub discovered: bool,
    pub error: Option<&'static str>,
    pub paging: bool,
    // Only entries with verified metadata need a copy. A streaming
    // replacement can arrive anywhere, including before the latest page.
    pub details: HashMap<u64, (Entry, AskDetail)>,
    pub expanded: HashMap<u64, Option<usize>>,
    numbers: Vec<u64>,
    sequence: Option<u64>,
    epoch: u64,
    asked: HashSet<u64>,
    fetching: bool,
    streaming: bool,
}

impl Read {
    pub fn current<'a>(&self, cx: &'a App) -> Option<&'a AgentSession> {
        let store = Store::global(cx)?;
        let c = store.read(cx).client();
        let id = self.session.as_ref()?;
        let s = c.sessions.open.as_ref()?;
        (self.connection == c.connection()
            && c.has_snapshot(&Topic::Agent(id.clone()))
            && &s.head.id == id
            && s.head.role == AgentRole::Assistant
            && s.head.workstream.is_none()
            && s.entries.first().is_none_or(|e| e.n > 0)
            && s.entries.windows(2).all(|pair| pair[0].n < pair[1].n))
        .then_some(s)
    }

    fn update_list(&mut self, s: &AgentSession, list: &ListState) {
        let numbers: Vec<_> = s.entries.iter().map(|e| e.n).collect();
        if self.numbers == numbers && list.item_count() != 0 {
            list.remeasure();
            return;
        }
        let before = list.logical_scroll_top();
        let tail = list.is_following_tail() || list.item_count() == 0;
        let anchor = self.numbers.get(before.item_ix.saturating_sub(1));
        list.reset(numbers.len() + 1);
        if tail {
            list.scroll_to_end()
        } else if let Some(n) = anchor
            && let Ok(i) = numbers.binary_search(n)
        {
            list.scroll_to(gpui::ListOffset {
                item_ix: i + 1,
                ..before
            });
        }
        self.numbers = numbers;
    }
}

impl Shell {
    pub(in crate::shell) fn sync_ask(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.ask.as_mut().filter(|p| p.open) else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        let client = store.read(cx).client();
        let connection = client.connection();
        if p.read.connection != connection {
            p.release(cx);
            let Some(connection) = connection else { return };
            p.read.connection = Some(connection);
            let visit = p.visit;
            let reply = store.update(cx, |s, _| s.call(&GetAssistant {}));
            cx.spawn(async move |shell, cx| {
                let reply = reply.await;
                let _ = shell.update(cx, |s, cx| {
                    let Some(panel) = s.ask.as_mut().filter(|a| a.visit == visit && a.open) else {
                        return;
                    };
                    if store.read(cx).client().connection() != Some(connection) {
                        return;
                    }
                    match reply {
                        Ok(a) => {
                            panel.read.discovered = true;
                            panel.read.session = a.session.clone();
                            if let Some(id) = a.session {
                                store.update(cx, |s, cx| s.watch(Topic::Agent(id), cx));
                            }
                        }
                        Err(_) => panel.read.error = Some("Ask is unavailable on this daemon."),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(id) = p.read.session.clone() else {
            return;
        };
        let topic = Topic::Agent(id.clone());
        let Some(page) = p.read.current(cx) else {
            if client.refused(&topic).is_some() || client.has_snapshot(&topic) {
                p.read.error = Some("Assistant transcript unavailable.");
            }
            p.evidence = None;
            return;
        };
        let seq = client.seq(&topic);
        let epoch = client.sessions.session_epoch;
        let streaming = matches!(
            page.head.state,
            SessionState::Working { .. } | SessionState::Queued { .. }
        );
        if p.read.epoch != epoch {
            p.read.epoch = epoch;
            p.read.sequence = None;
            p.read.asked.clear();
            p.read.details.clear();
            p.read.expanded.clear();
            p.read.error = None;
            p.read.fetching = false;
            p.read.paging = false;
            p.evidence = None;
        }
        if p.read.sequence != seq {
            if !streaming || !p.read.streaming {
                p.stopped = false;
            }
            // Streaming replaces a numbered Words entry in place. A completed
            // answer must be verified again even if its number did not change.
            if p.read.streaming && !streaming {
                p.read.asked.clear();
            }
            p.read.details.retain(|n, (original, _)| {
                let same = page
                    .entries
                    .binary_search_by_key(n, |e| e.n)
                    .is_ok_and(|i| page.entries[i] == *original);
                if !same {
                    p.read.asked.remove(n);
                    p.read.expanded.remove(n);
                }
                same
            });
            p.read.sequence = seq;
            p.read.streaming = streaming;
        }
        p.read.update_list(page, &p.list);
        if p.read.fetching || p.read.error.is_some() {
            return;
        }
        let entries: Vec<_> = page
            .entries
            .iter()
            .rev()
            .skip(usize::from(
                streaming
                    && page
                        .entries
                        .last()
                        .is_some_and(|e| matches!(e.what, EntryWhat::Words { .. })),
            ))
            .filter(|e| {
                matches!(e.what, EntryWhat::Words { .. } | EntryWhat::You { .. })
                    && !p.read.asked.contains(&e.n)
            })
            .take(MAX_ASK_ENTRIES)
            .map(|e| e.n)
            .collect();
        if entries.is_empty() {
            return;
        }
        let request = GetAskDetails {
            session: id,
            entries,
        };
        let reply = store.update(cx, |s, _| s.call(&request));
        p.read.fetching = true;
        let visit = p.visit;
        cx.spawn(async move |shell, cx| {
            let result = reply.await;
            let _ = shell.update(cx, |s, cx| {
                let Some(p) = s
                    .ask
                    .as_mut()
                    .filter(|p| p.visit == visit && p.read.epoch == epoch)
                else {
                    return;
                };
                p.read.fetching = false;
                let Some(page) = p.read.current(cx) else {
                    return;
                };
                if store.read(cx).client().seq(&topic) == seq {
                    match result {
                        Ok(answer)
                            if answer.check_for(&request).is_ok()
                                && answer.details.iter().all(|d| {
                                    page.entries
                                        .binary_search_by_key(&d.n(), |e| e.n)
                                        .is_ok_and(|i| d.matches_entry(&page.entries[i]))
                                }) =>
                        {
                            p.read.asked.extend(request.entries);
                            for d in answer.details {
                                if let Ok(i) = page.entries.binary_search_by_key(&d.n(), |e| e.n) {
                                    p.read.details.insert(d.n(), (page.entries[i].clone(), d));
                                }
                            }
                        }
                        _ => {
                            p.read.error =
                                Some("Verified references unavailable. Reopen Ask to refresh.")
                        }
                    }
                }
                s.sync_ask(cx);
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn ask_older(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.ask.as_mut().filter(|p| p.open && !p.read.paging) else {
            return;
        };
        let Some(page) = p.read.current(cx) else {
            return;
        };
        let Some(before) = page.next.clone() else {
            return;
        };
        let Some(store) = Store::global(cx) else {
            return;
        };
        let epoch = p.read.epoch;
        let visit = p.visit;
        p.read.paging = true;
        let request = GetTranscript {
            session: page.head.id.clone(),
            before: Some(before),
            limit: Some(50),
        };
        let reply = store.update(cx, |s, _| s.call(&request));
        cx.spawn(async move |shell, cx| {
            let result = reply.await;
            let _ = shell.update(cx, |s, cx| {
                let Some(p) = s
                    .ask
                    .as_mut()
                    .filter(|p| p.visit == visit && p.read.epoch == epoch)
                else {
                    return;
                };
                p.read.paging = false;
                if p.read
                    .current(cx)
                    .is_none_or(|page| page.next != request.before)
                {
                    return;
                }
                match result {
                    Ok(page)
                        if page.next != request.before
                            && page.entries.len() <= 50
                            && page.entries.last().is_none_or(|e| e.n > 0)
                            && page.entries.windows(2).all(|pair| pair[0].n > pair[1].n) =>
                    {
                        store.update(cx, |s, _| s.sessions_mut().older(page));
                        s.sync_ask(cx);
                    }
                    _ => p.error = Some("Couldn’t load older messages."),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub visit: u64,
    epoch: u64,
    seq: Option<u64>,
}
impl Panel {
    pub(super) fn stamp(&self) -> Stamp {
        Stamp {
            visit: self.visit,
            epoch: self.read.epoch,
            seq: self.read.sequence,
        }
    }
    pub(super) fn matches(&self, stamp: Stamp, cx: &App) -> bool {
        self.open
            && self.stamp() == stamp
            && self.read.current(cx).is_some_and(|page| {
                let Some(s) = Store::global(cx) else {
                    return false;
                };
                let c = s.read(cx).client();
                c.sessions.session_epoch == stamp.epoch
                    && c.seq(&Topic::Agent(page.head.id.clone())) == stamp.seq
            })
    }
}
