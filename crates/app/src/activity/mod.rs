//! Activity is a history of attempts. Even two approvals of the same
//! revision have distinct Activity IDs and can have different outcomes.
pub(crate) mod data;
mod detail;
#[cfg(test)]
mod fixtures;
mod list;
#[cfg(test)]
mod tests;
mod words;

use armageddon_proto::local_api::{
    ActivityId, Topic, WorkstreamId,
    activity::{ActivityFilter, ActivityItem, ActivityPage, Happened, ListActivity},
    proposals::GetProposal,
};
use gpui::{App, Context, FocusHandle, ListAlignment, ListState, Render, Window, prelude::*, px};

use crate::api::store::Store;

pub(crate) struct Activity {
    pub(crate) focus: FocusHandle,
    detail_focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    filter_focus: FocusHandle,
    /// The filter menu's items: the filters, then Include archived.
    menu_items: Vec<FocusHandle>,
    _timer: gpui::Task<()>,
    menu: bool,
    pub(crate) embedded: bool,
    pub(crate) after_toggle: bool,
    query: ListActivity,
    page: ActivityPage,
    rows: ListState,
    selected: Option<ActivityId>,
    detail: Option<Result<detail::History, &'static str>>,
    read: u64,
    serial: u64,
    online: bool,
    request: u64,
    paging: bool,
    error: Option<&'static str>,
}

impl Activity {
    #[cfg(test)]
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self::with_workstream(
            "ws_00000000000000000000000000"
                .parse()
                .expect("valid sentinel workstream id"),
            false,
            cx,
        )
    }

    pub(crate) fn for_workstream(workstream_id: WorkstreamId, cx: &mut Context<Self>) -> Self {
        Self::with_workstream(workstream_id, true, cx)
    }

    fn with_workstream(
        workstream_id: WorkstreamId,
        embedded: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let rows = ListState::new(0, ListAlignment::Top, px(160.));
        let view = cx.weak_entity();
        rows.set_scroll_handler(move |_, _, cx| {
            let view = view.clone();
            cx.defer(move |cx| {
                let _ = view.update(cx, |a, cx| {
                    let last = a.rows.item_count().saturating_sub(1);
                    if a.rows
                        .bounds_for_item(last)
                        .is_some_and(|b| b.top() <= a.rows.viewport_bounds().bottom())
                    {
                        a.more(cx);
                    }
                });
            });
        });
        // Running source lapses and the date headings change without a push.
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(60))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let mut view = Self {
            _timer: timer,
            focus: cx.focus_handle(),
            detail_focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            filter_focus: cx.focus_handle().tab_stop(true),
            menu_items: crate::ui::menu_items(list::MENU_ITEMS, cx),
            menu: false,
            embedded,
            after_toggle: false,
            query: ListActivity {
                workstream_id,
                filter: ActivityFilter::All,
                archived: false,
                before: None,
                limit: None,
            },
            page: data::empty(),
            rows,
            selected: None,
            detail: None,
            read: 0,
            serial: 0,
            online: false,
            request: 0,
            paging: false,
            error: None,
        };
        if let Some(store) = Store::global(cx) {
            store.update(cx, |s, cx| s.watch(Topic::Activity, cx));
            cx.observe(&store, |this, _, cx| this.follow(cx)).detach();
            cx.on_release(|_, cx| {
                if let Some(store) = Store::global(cx) {
                    store.update(cx, |s, cx| s.unwatch(&Topic::Activity, cx));
                }
            })
            .detach();
            view.follow(cx);
        }
        view
    }

    fn current(&self) -> Option<&ActivityItem> {
        let id = self.selected.as_ref()?;
        self.page.items.iter().find(|i| i.id == *id)
    }

    fn live(&self, cx: &App) -> bool {
        self.online
            && Store::global(cx).is_some_and(|s| {
                let c = s.read(cx).client();
                c.has_snapshot(&Topic::Activity) && c.activity.serial == self.serial
            })
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let client = store.read(cx).client();
        if !client.has_snapshot(&Topic::Activity) {
            self.online = false;
            self.read += 1;
            self.request += 1;
            self.paging = false;
            self.menu = false;
            self.error = client
                .refused(&Topic::Activity)
                .map(|_| "Couldn’t load Activity");
            cx.notify();
            return;
        }
        let feed = &client.activity;
        if self.online && self.serial == feed.serial {
            return;
        }
        let before = self.serial;
        let fresh = !self.online || feed.epoch > before;
        self.online = true;
        self.serial = feed.serial;
        if fresh {
            self.request += 1;
            self.paging = false;
            self.read += 1;
            self.detail = None;
        }
        if fresh
            && !self.embedded
            && feed.epoch == feed.serial
            && self.query.filter == ActivityFilter::All
            && !self.query.archived
            && self.query.before.is_none()
            && (feed.first.next.is_none()
                || (self.page.items.len() <= feed.first.items.len()
                    && self
                        .selected
                        .as_ref()
                        .is_none_or(|id| feed.first.items.iter().any(|row| &row.id == id))))
        {
            self.replace(feed.first.clone(), cx);
        } else if fresh
            && self.embedded
            && self.query.filter == ActivityFilter::All
            && !self.query.archived
            && self.query.before.is_none()
            && feed.first.next.is_none()
        {
            let filtered = ActivityPage {
                items: feed
                    .first
                    .items
                    .iter()
                    .filter(|item| item.workstream_id == self.query.workstream_id)
                    .cloned()
                    .collect(),
                next: None,
            };
            self.replace(filtered, cx);
        } else if !fresh
            && before + 1 == feed.serial
            && let Some(item) = &feed.last
            && (!self.embedded || item.workstream_id == self.query.workstream_id)
            && let Some(row) = self.page.items.iter_mut().find(|r| r.id == item.id)
        {
            // Filters depend on kind and original authorship, never on outcome.
            *row = (**item).clone();
            if self.selected.as_ref() == Some(&row.id) {
                self.load_detail(cx);
            }
            cx.notify();
        } else if !self.paging {
            // An outstanding reader already checks the serial and will
            // refresh once, even if many changes arrived in between.
            self.refresh(cx);
        }
    }

    fn filter(&mut self, query: ListActivity, cx: &mut Context<Self>) {
        self.menu = false;
        if !self.live(cx) {
            cx.notify();
            return;
        }
        if self.query != query {
            self.query = query;
            self.page = data::empty();
            self.rows.reset(0);
            self.selected = None;
            self.detail = None;
            self.read += 1;
        }
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.fetch(false, cx);
    }

    fn more(&mut self, cx: &mut Context<Self>) {
        if !self.paging && self.page.next.is_some() && self.error.is_none() {
            self.fetch(true, cx);
        }
    }

    // Only the store knows order (its seq isn't in ActivityItem), archived
    // membership and whether the first revision was written by an agent.
    fn fetch(&mut self, append: bool, cx: &mut Context<Self>) {
        if !self.live(cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        self.request += 1;
        let token = self.request;
        let serial = self.serial;
        let mut query = self.query.clone();
        if append {
            query.before = self.page.next.clone();
        }
        self.paging = true;
        self.error = None;
        cx.notify();
        let extent = if append { 0 } else { self.page.items.len() };
        cx.spawn(async move |this, cx| {
            let mut page = data::empty();
            let mut cursors = std::collections::HashSet::new();
            let mut ids = std::collections::HashSet::new();
            let mut checked_boundary = false;
            loop {
                let call = store.update(cx, |s, _| s.call(&query));
                let result = call.await;
                let again = this.update(cx, |this, cx| {
                    if token != this.request {
                        return false;
                    }
                    if !this.live(cx) || serial != this.serial {
                        if !this.live(cx) {
                            this.follow(cx);
                        }
                        if token == this.request && this.live(cx) {
                            this.refresh(cx);
                        }
                        return false;
                    }
                    let Ok(batch) = result else {
                        this.paging = false;
                        this.error = Some("Couldn’t load Activity");
                        cx.notify();
                        return false;
                    };
                    let count = page.items.len();
                    page.items
                        .extend(batch.items.into_iter().filter(|i| ids.insert(i.id.clone())));
                    if let Some(next) = &batch.next
                        && (page.items.len() == count
                            || !cursors.insert(next.clone())
                            || query.before.as_ref() == Some(next))
                    {
                        this.paging = false;
                        this.error = Some("Couldn’t load the next page");
                        cx.notify();
                        return false;
                    }
                    page.next = batch.next;
                    if !append && page.next.is_some() {
                        // A new item can push the selection off the last loaded
                        // page. Look one page farther, but never walk the whole
                        // history for a row that was archived.
                        if page.items.len() < extent {
                            query.before = page.next.clone();
                            return true;
                        }
                        if !checked_boundary
                            && this.selected.as_ref().is_some_and(|id| !ids.contains(id))
                        {
                            checked_boundary = true;
                            query.before = page.next.clone();
                            return true;
                        }
                    }
                    this.paging = false;
                    if append {
                        for item in page.items.drain(..) {
                            if !this.page.items.iter().any(|i| i.id == item.id) {
                                this.page.items.push(item);
                            }
                        }
                        this.page.next = page.next.take();
                        this.rows.splice(
                            this.rows.item_count()..this.rows.item_count(),
                            this.page.items.len() - this.rows.item_count(),
                        );
                        cx.notify();
                    } else {
                        this.replace(std::mem::replace(&mut page, data::empty()), cx);
                    }
                    false
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn replace(&mut self, page: ActivityPage, cx: &mut Context<Self>) {
        let mut top = self.rows.logical_scroll_top();
        let anchor = self.page.items.get(top.item_ix).map(|r| &r.id);
        let old = self
            .page
            .items
            .iter()
            .position(|i| Some(&i.id) == self.selected.as_ref())
            .unwrap_or(0);
        let at = page
            .items
            .iter()
            .position(|i| Some(&i.id) == self.selected.as_ref())
            .unwrap_or(old.min(page.items.len().saturating_sub(1)));
        top.item_ix = page
            .items
            .iter()
            .position(|i| Some(&i.id) == anchor)
            .unwrap_or_else(|| top.item_ix.min(page.items.len().saturating_sub(1)));
        self.rows.reset(page.items.len());
        if !page.items.is_empty() {
            self.rows.scroll_to(top);
        }
        let selected = page.items.get(at).map(|i| i.id.clone());
        if selected != self.selected {
            self.scroll = gpui::ScrollHandle::new();
        }
        self.selected = selected;
        self.page = page;
        self.error = None;
        self.load_detail(cx);
        cx.notify();
    }

    fn select(&mut self, id: ActivityId, cx: &mut Context<Self>) {
        let Some(at) = self.page.items.iter().position(|i| i.id == id) else {
            return;
        };
        self.rows.scroll_to_reveal_item(at);
        self.menu = false;
        // Archived workstreams have no topic pushes. Selecting the same
        // item again is an explicit request for its current outcome.
        if self.selected.as_ref() == Some(&id) && self.query.archived && self.online {
            if !self.paging {
                self.refresh(cx);
            }
            return;
        }
        if self.selected.as_ref() != Some(&id) || self.online {
            self.scroll = gpui::ScrollHandle::new();
            self.selected = Some(id);
            self.load_detail(cx);
        }
        if at + 1 == self.page.items.len() {
            self.more(cx);
        }
        cx.notify();
    }

    fn load_detail(&mut self, cx: &mut Context<Self>) {
        self.read += 1;
        self.detail = None;
        let Some(ActivityItem {
            item: Happened::Action { proposal, .. },
            ..
        }) = self.current()
        else {
            return;
        };
        if !self.live(cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let token = self.read;
        let id = proposal.id.clone();
        let result = store.update(cx, |s, _| s.call(&GetProposal { id }));
        cx.spawn(async move |this, cx| {
            let got = result.await;
            let _ = this.update(cx, |this, cx| {
                // The store may have applied a push just before this callback.
                // A change to our row invalidates the read, an unrelated one doesn't.
                if !this.live(cx) {
                    this.follow(cx);
                }
                if this.read != token || !this.online {
                    return;
                }
                let Some(item) = this.current() else {
                    return;
                };
                this.detail = Some(
                    got.ok()
                        .and_then(|p| detail::history(item, p))
                        .ok_or("The approved version isn’t available"),
                );
                cx.notify();
            });
        })
        .detach();
    }
}
