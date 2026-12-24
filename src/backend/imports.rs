//! Fetches what a bridge has from before it was connected, one window at a time, beside its own
//! scans. `history` decides which window comes next. An import only makes old events searchable:
//! nothing is sorted, proposed or outdated by it, and nobody is woken or notified.
use super::*;
use crate::history::{Answer, Asked, GRACE, PATIENCE, Trouble};
use armageddon_proto::{self as p, ErrorCode};
use std::collections::{BTreeMap, HashSet};

fn internal(why: &str) -> Trouble {
    Trouble {
        code: ErrorCode::Internal,
        why: why.into(),
        hopeless: false,
    }
}

/// What a report says about the window that was asked for. It can only speak for that one.
fn answer(asked: &Asked, r: &p::ScanReport) -> Answer {
    let from = r.window.from().as_jiff();
    // An event in the first part of a second that is only partly covered may be missing.
    let from = from.as_second() + Time::from(from.subsec_nanosecond() > 0);
    match r.status {
        p::ScanStatus::Complete if r.window.to().as_jiff().as_second() < asked.window.to => {
            Answer::Failed(internal("The bridge read other dates than these."))
        }
        p::ScanStatus::Complete => Answer::Complete {
            from,
            note: p::text::cleaned(r.note.as_deref().unwrap_or_default(), 200),
        },
        p::ScanStatus::Partial => Answer::Partial(protocol::trouble(r.error.as_ref())),
        p::ScanStatus::Failed => Answer::Failed(protocol::trouble(r.error.as_ref())),
    }
}

impl State {
    /// The connection of an import that has made this request, not too long ago.
    fn importing(&mut self, id: Id, request: &p::RequestId) -> Option<&mut Connection> {
        let i = self.connections.iter().position(|c| c.id == id)?;
        self.connections[i].history.request(request)?;
        Some(&mut self.connections[i])
    }

    /// Notes what a bridge could read of a window. None if no import has asked for it, and false if
    /// it is about another place.
    pub(super) fn import_reported(&mut self, id: Id, r: &p::ScanReport) -> Option<bool> {
        let request = r.request_id.as_ref()?;
        let c = self.importing(id, request)?;
        let asked = c.history.request(request)?;
        if asked.scope != r.scope.as_str() {
            return Some(false);
        }
        let answer = answer(asked, r);
        c.import_answered(request, answer, now());
        Some(true)
    }

    /// The end of a request. The report before it has said what is here, so the next window can
    /// follow. False if no import has made this request.
    pub(super) fn import_ended(&mut self, id: Id, r: &p::RequestOutcome) -> bool {
        let failed = r.status == p::requests::RequestStatus::Failed;
        if let Some(c) = self.importing(id, &r.request_id)
            && let Some(asked) = &mut c.history.asked
            && asked.request == r.request_id
            && !asked.answered
            && !failed
        {
            // A bridge that is asked again after a restart can say this before it has sent the rest.
            asked.until = asked.until.min(now() + GRACE);
            return true;
        }
        self.import_failed(id, &r.request_id, protocol::trouble(r.error.as_ref()))
    }

    pub(super) fn import_failed(&mut self, id: Id, request: &p::RequestId, t: Trouble) -> bool {
        let Some(c) = self.importing(id, request) else {
            return false;
        };
        if c.history.asked.as_ref().map(|asked| &asked.request) == Some(request) {
            // This changes nothing after a report.
            c.import_answered(request, Answer::Failed(t), now());
            c.history.put_aside();
        }
        true
    }

    /// Stores what a bridge has brought from its past, each with the place that it was found in.
    /// It is old, however late it comes. What a scan or a lookup has brought stays as it is, and
    /// so does what somebody has linked, unlinked, queued or referred to.
    pub(super) fn imported(&mut self, id: Id, at: Time, found: Vec<Delivery>) {
        let Some(c) = self.connection(id) else {
            return;
        };
        let source = c.builtin().unwrap_or(c.source);
        let mut stored = bridges::again(&self.events, id, &found);
        let cited = if stored.is_empty() {
            HashSet::new()
        } else {
            self.cited()
        };
        let mut new = BTreeMap::<String, usize>::new();
        for mut data in found.into_iter().filter(|data| !data.key.is_empty()) {
            if let Some(&i) = stored.get(&data.key) {
                if self.events[i].untouched() && !cited.contains(&self.events[i].id) {
                    stale::keep_place(&self.events[i].data, &mut data);
                    if *self.events[i].data != data {
                        let e = &mut self.events[i];
                        e.revision += u64::from(stale::edited(e, &data));
                        e.data = data.into();
                    }
                }
                continue;
            }
            stored.insert(data.key.clone(), self.events.len());
            *new.entry(data.scope.clone()).or_default() += 1;
            let event = self.id();
            self.events.push(Event {
                id: event,
                connection: id,
                source,
                data: data.into(),
                received: at,
                revision: 1,
                imported: true,
                ..Default::default()
            });
        }
        if new.is_empty() {
            return;
        }
        // The sorting queue has passed them by.
        self.intake_cursor = Some(self.next);
        if let Some(c) = self.connections.iter_mut().find(|c| c.id == id) {
            for (scope, count) in new {
                c.history.scopes.entry(scope).or_default().events += count;
            }
        }
    }

    /// The events that a draft, a suggestion or an open review refers to.
    fn cited(&self) -> HashSet<Id> {
        let drafts = self.proposals.iter();
        let drafts = drafts.flat_map(|p| p.events.iter().copied().chain(p.changed_by));
        let reviews = self.reviews.iter().filter(|r| r.open());
        let evidence = reviews.flat_map(|r| r.drafts.iter().flat_map(|d| &d.evidence));
        drafts.chain(evidence.map(|e| e.event)).collect()
    }
}

impl Event {
    /// Whether nothing but imports has had to do with it.
    fn untouched(&self) -> bool {
        self.imported
            && !self.pending
            && self.links.is_empty()
            && self.removed_links.is_empty()
            && self.reworded.is_empty()
            && self.changed == 0
            && self.moved == [None, None]
    }
}

impl Engine {
    /// Keeps every import going: one window at a time for each connection, all of them at once.
    pub(super) fn tick_imports(&mut self, at: Time) {
        let state = self.state.clone();
        let imports = state.connections.iter();
        let imports = imports.filter(|c| c.history.running || c.history.asked.is_some());
        for id in imports.map(|c| c.id) {
            if self.import_window(id, at).is_none() {
                continue;
            }
            let Some(c) = self.state.connection(id) else {
                continue;
            };
            if let Err(why) = self.protocol.ask_history(c) {
                let request = c.history.asked.as_ref().map(|asked| asked.request.clone());
                self.change(|s| {
                    let trouble = Trouble {
                        hopeless: true,
                        ..internal(&why)
                    };
                    request.map(|request| s.import_failed(id, &request, trouble));
                    Ok(())
                });
            }
        }
    }

    /// Sees to it that there is a window to ask for, if one is due.
    fn import_window(&mut self, id: Id, at: Time) -> Option<()> {
        if self.state.connection(id)?.import_overdue(at) {
            self.stop_import(id, |c| c.drop_import(at));
        }
        let c = self.state.connection(id)?;
        if c.history.asked.is_none() {
            let (scope, window) = c.can_import().then(|| c.next_import(at))??;
            let asked = Asked {
                request: protocol::request_id().ok()?,
                scope,
                window,
                until: at + PATIENCE + GRACE,
                answered: false,
            };
            self.change(|s| {
                let c = s.connections.iter_mut().find(|c| c.id == id);
                c.ok_or("Connection removed")?.import_asked(asked);
                Ok(())
            });
        }
        Some(())
    }

    /// Cancels an import. What it has brought stays, also what is still on its way.
    pub(super) fn cancel_import(&mut self, id: Id) {
        self.stop_import(id, |c| c.history.cancel());
    }

    /// Lets go of a request, here and at the bridge.
    fn stop_import(&mut self, id: Id, stop: impl FnOnce(&mut Connection) -> Option<p::RequestId>) {
        let mut open = None;
        self.change(|s| {
            let c = s.connections.iter_mut().find(|c| c.id == id);
            open = stop(c.ok_or("Connection removed")?);
            Ok(())
        });
        if let Some((c, request)) = self.state.connection(id).zip(open) {
            self.protocol.cancel_request(c, request);
        }
    }
}
