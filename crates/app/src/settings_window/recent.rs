//! One bounded page on the current bridge. Reads may refresh it. The only
//! way into CheckAction is a deliberate Check followed by a matching read.
mod model;
#[cfg(test)]
mod tests;
mod view;

use super::{Page, SettingsWindow};
use crate::api::store::Store;
use armageddon_proto::{
    IdempotencyKey,
    local_api::{Bridge, BridgeStatus, Capability, Cursor, recent::*},
};
use gpui::{App, Context, Entity, prelude::*};
use model::Row;

const LIMIT: u32 = 5;

struct Owner {
    connection: u64,
    bridge: Bridge,
    operate: bool,
}

impl Owner {
    fn matches(&self, s: &Store, b: &Bridge) -> bool {
        let a = &self.bridge;
        s.client().connection() == Some(self.connection)
            && s.has_bridges_snapshot()
            && s.can(Capability::Read)
            && s.can(Capability::Operate) == self.operate
            && a.id == b.id
            && a.registered_at == b.registered_at
            && a.name == b.name
            && a.enabled == b.enabled
            && a.mode == b.mode
            && a.hello == b.hello
            && !matches!(b.status, BridgeStatus::Removing { .. })
    }
}

#[derive(Default)]
pub(super) struct Recent {
    owner: Option<Owner>,
    reveal: std::rc::Rc<std::cell::RefCell<Option<gpui::FocusHandle>>>,
    focus: std::cell::RefCell<std::collections::HashMap<String, gpui::FocusHandle>>,
    epoch: u64,
    rows: Vec<Row>,
    before: Option<Cursor>,
    next: Option<Cursor>,
    busy: bool,
    loaded: bool,
    note: Option<&'static str>,
    // A check already dispatched stays busy even if the page is reopened.
    checking: std::collections::HashSet<IdempotencyKey>,
}

impl Recent {
    #[cfg(test)]
    pub(super) fn settled(&self) -> bool {
        !self.busy && (self.loaded || self.note.is_some())
    }

    fn reset(&mut self, owner: Option<Owner>) {
        *self = Self {
            epoch: self.epoch.wrapping_add(1),
            owner,
            checking: std::mem::take(&mut self.checking),
            ..Default::default()
        };
    }

    fn install(&mut self, mut page: RecentPage, before: Option<Cursor>, bridge: &Bridge) -> bool {
        if page.items.len() > LIMIT as usize
            || page.next.is_some() && (page.next == before || page.items.is_empty())
        {
            return false;
        }
        // Stable for equal times. The daemon supplies the tie order and cursor.
        page.items.sort_by_key(|i| std::cmp::Reverse(i.at));
        let rows: Vec<_> = page
            .items
            .into_iter()
            .map(|item| Row::new(item, bridge))
            .collect();
        if rows
            .iter()
            .enumerate()
            .any(|(i, row)| rows[..i].iter().any(|r| r.key.id() == row.key.id()))
        {
            return false;
        }
        self.focus.get_mut().retain(|id, _| {
            rows.iter().any(|row| {
                id.split_once('/')
                    .is_some_and(|(_, key)| row.key.id() == key)
            }) || matches!(id.as_str(), "Newest" | "Older" | "Refresh")
        });
        self.rows = rows;
        self.before = before;
        self.next = page.next;
        self.loaded = true;
        self.note = None;
        true
    }
}

impl SettingsWindow {
    fn current_recent(&self, epoch: u64, cx: &App) -> Option<Entity<Store>> {
        let owner = self.recent.owner.as_ref()?;
        let store = Store::global(cx)?;
        let s = store.read(cx);
        let b = s.bridges().iter().find(|b| b.id == owner.bridge.id)?;
        (self.recent.epoch == epoch
            && self.page == Page::Bridge(b.id.clone())
            && owner.matches(s, b))
        .then_some(store)
    }

    pub(super) fn sync_recent(&mut self, tick: bool, cx: &mut Context<Self>) {
        if self.current_recent(self.recent.epoch, cx).is_some() {
            if tick
                && !self.recent.busy
                && self.recent.before.is_none()
                && self.recent.note.is_none()
            {
                self.read_recent(None, None, cx);
            }
            return;
        }
        let active = Store::global(cx).and_then(|store| {
            let s = store.read(cx);
            let Page::Bridge(id) = &self.page else {
                return None;
            };
            let b = s.bridges().iter().find(|b| &b.id == id)?;
            if !s.has_bridges_snapshot()
                || !s.can(Capability::Read)
                || matches!(b.status, BridgeStatus::Removing { .. })
            {
                return None;
            }
            Some(Owner {
                connection: s.client().connection()?,
                bridge: b.clone(),
                operate: s.can(Capability::Operate),
            })
        });
        if self.recent.owner.is_some() || active.is_some() {
            self.recent.reset(active);
            if self.recent.owner.is_some() {
                self.read_recent(None, None, cx);
            }
            cx.notify();
        }
    }

    fn read_recent(&mut self, before: Option<Cursor>, check: Option<Row>, cx: &mut Context<Self>) {
        let Some(store) = self.current_recent(self.recent.epoch, cx) else {
            return;
        };
        let Some(owner) = &self.recent.owner else {
            return;
        };
        if self.recent.busy {
            return;
        }
        let query = GetRecent {
            bridge: owner.bridge.id.clone(),
            before: before.clone(),
            limit: Some(LIMIT),
        };
        self.recent.busy = true;
        self.recent.epoch = self.recent.epoch.wrapping_add(1);
        let epoch = self.recent.epoch;
        let reply = store.update(cx, |s, _| s.call(&query));
        cx.spawn(async move |this, cx| {
            let answer = reply.await;
            this.update(cx, |this, cx| {
                let Some(store) = this.current_recent(epoch, cx) else {
                    return;
                };
                this.recent.busy = false;
                cx.notify();
                let Some(bridge) = this.bridges.iter().find(|b| b.id == query.bridge) else {
                    return;
                };
                if !answer.is_ok_and(|page| this.recent.install(page, before, bridge)) {
                    this.recent.note = Some("Couldn’t refresh Recent.");
                    return;
                }
                let Some(old) = check else { return };
                let Some(row) = this.recent.rows.iter().find(|r| r.same_call(&old)) else {
                    this.recent.note = Some("That action moved. Review the current page.");
                    return;
                };
                // A fresh result may already have settled this action.
                if *row == old && row.unknown().is_some() {
                    this.check_recent(old, store, cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn check_recent(&mut self, old: Row, store: Entity<Store>, cx: &mut Context<Self>) {
        let Some(key) = old.unknown().cloned() else {
            return;
        };
        let Some(owner) = &self.recent.owner else {
            return;
        };
        if !owner.operate
            || !owner.bridge.enabled
            || !store.read(cx).can(Capability::Operate)
            || !self.recent.checking.insert(key.clone())
        {
            return;
        }
        let bridge = owner.bridge.id.clone();
        let params = CheckAction {
            bridge: bridge.clone(),
            idempotency_key: key.clone(),
        };
        let epoch = self.recent.epoch;
        self.recent.busy = true;
        let answer = store.update(cx, |s, _| s.call(&params));
        cx.spawn(async move |this, cx| {
            let reply = answer.await;
            this.update(cx, |this, cx| {
                this.recent.checking.remove(&key);
                cx.notify();
                if this.current_recent(epoch, cx).is_none() {
                    return;
                }
                this.recent.busy = false;
                let Some(bridge) = this.bridges.iter().find(|b| b.id == bridge) else {
                    return;
                };
                let Some(current) = this.recent.rows.iter_mut().find(|r| **r == old) else {
                    return;
                };
                if let Ok(item) = reply {
                    let row = Row::new(item, bridge);
                    if row.same_call(&old) {
                        this.recent.note = row
                            .unknown()
                            .map(|_| "Checked. The outcome is still unknown.");
                        *current = row;
                        return;
                    }
                }
                this.recent.note = Some("Couldn’t confirm the outcome. Refresh Recent.");
            })
            .ok();
        })
        .detach();
    }
}
