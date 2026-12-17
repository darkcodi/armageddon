//! One local investigation per source. Read its choices on both sides of
//! bridges.list before showing, reviewing and committing a change.
mod editor;
#[cfg(test)]
mod tests;
mod view;

use super::{Page, SettingsWindow, autonomy::same_setup_bridges};
use crate::api::{client::CallError, store::Store};
use armageddon_proto::{
    BridgeId, Ref, ScopeId,
    local_api::{
        ApiErrorCode, Bridge, BridgeStatus, Capability, agents::incident::*, bridges::ListBridges,
    },
};
use gpui::{App, Context, Entity, FocusHandle, ScrollHandle, Window, prelude::*};
use gpui_component::{
    WindowExt as _,
    dialog::DialogId,
    input::{InputState, TextareaState},
};

const CHANGED: &str = "The investigation or its connections changed. Reload to check.";
const UNKNOWN: &str = "The change may have gone through. Reload to check what was saved.";
const UNSUPPORTED: &str = "This daemon doesn’t support alert investigations.";
const READ_FAILED: &str = "Couldn’t load alert investigations. Try reloading.";
const REFUSED: &str = "The daemon refused this change. Reload and check the settings.";

fn live(b: &Bridge) -> bool {
    b.enabled && matches!(b.status, BridgeStatus::Ok { .. })
}

fn source(b: &Bridge) -> bool {
    b.hello
        .as_ref()
        .is_some_and(|h| h.system.as_str() == "splunk")
}

// Keep the declarations that can affect this editor. Ignore health timestamps,
// coverage ticks and unrelated bridges. The daemon owns the private identities.
#[derive(Clone)]
struct Owner {
    socket: u64,
    bridge: Bridge,
    destinations: Vec<Bridge>,
}

impl Owner {
    fn from(socket: u64, id: &BridgeId, rows: &[Bridge]) -> Option<Self> {
        let mut matches = rows.iter().filter(|b| b.id == *id);
        let bridge = matches.next()?;
        // A former Splunk registration can still have a removable mapping.
        // The settings reply decides whether to show anything in that case.
        if matches.next().is_some() || matches!(bridge.status, BridgeStatus::Removing { .. }) {
            return None;
        }
        let destinations = rows
            .iter()
            .filter(|b| {
                source(bridge)
                    && b.hello
                        .as_ref()
                        .is_some_and(|h| h.system.as_str() == "slack")
                    && live(b)
            })
            .cloned()
            .collect();
        Some(Self {
            socket,
            bridge: bridge.clone(),
            destinations,
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.socket == other.socket
            && live(&self.bridge) == live(&other.bridge)
            && same_setup_bridges(
                std::slice::from_ref(&self.bridge),
                std::slice::from_ref(&other.bridge),
            )
            && same_setup_bridges(&self.destinations, &other.destinations)
    }

    fn destination(&self, c: &IncidentChannel) -> Option<&Bridge> {
        self.destinations.iter().find(|b| {
            b.id == c.bridge
                && b.hello.as_ref().is_some_and(|h| {
                    h.account.as_ref().is_some_and(|a| a.id == c.account)
                        && h.action_kinds
                            .iter()
                            .any(|a| a.kind.as_str() == "message.send")
                        && h.scopes
                            .iter()
                            .any(|s| s.id == c.scope && s.kind == "channel")
                })
        })
    }

    fn supports(&self, page: &IncidentSettings) -> bool {
        if page.source != IncidentSourceState::Ready {
            return true;
        }
        live(&self.bridge)
            && self.bridge.hello.as_ref().is_some_and(|h| {
                h.system.as_str() == "splunk"
                    && h.request_kinds.iter().any(|k| k.kind.as_str() == "search")
                    && h.event_kinds
                        .iter()
                        .any(|k| matches!(k.as_str(), "alert.fired" | "query.threshold_breached"))
                    && page
                        .scopes
                        .iter()
                        .all(|id| h.scopes.iter().any(|s| s.id == *id))
            })
            && page.channels.iter().all(|c| self.destination(c).is_some())
    }
}

#[derive(Default, PartialEq, Eq)]
enum Pending {
    #[default]
    Idle,
    Reading,
    Writing,
}

#[derive(Default)]
pub(super) struct Investigation {
    owner: Option<Owner>,
    epoch: u64,
    pending: Pending,
    page: Option<IncidentSettings>,
    unsupported: Option<u64>,
    note: Option<&'static str>,
    editor: Option<Editor>,
    focus: std::collections::HashMap<String, FocusHandle>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    Scope,
    Unit,
    Channel,
}

struct Fields {
    scope: Option<ScopeId>,
    subject: Entity<InputState>,
    query: Entity<TextareaState>,
    metric: Entity<InputState>,
    unit: Option<IncidentUnit>,
    channel: Option<IncidentChannel>,
}
struct Editor {
    dialog: DialogId,
    fields: Option<Fields>,
    pick: Option<(Pick, usize)>,
    reviewed: Option<ApplyIncidentSettings>,
    error: Option<&'static str>,
    scroll: ScrollHandle,
    replaced: bool,
}

impl Investigation {
    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }
    fn ready(&self) -> bool {
        self.pending == Pending::Idle
            && self.note.is_none()
            && self.page.is_some()
            && self.owner.is_some()
    }
    fn disarm(&mut self, note: &'static str) {
        self.epoch += 1;
        self.note = Some(note);
        self.pending = Pending::Idle;
        if let Some(e) = &mut self.editor {
            e.reviewed = None;
            e.pick = None;
            e.error = None;
        }
    }
    fn focus(&mut self, key: &str, cx: &mut App) -> FocusHandle {
        self.focus
            .entry(key.to_owned())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }
}

enum Read {
    Load,
    Review(ApplyIncidentSettings),
    Save(ApplyIncidentSettings),
}

fn read_error(err: CallError) -> &'static str {
    match err {
        CallError::Api(e) if e.code == ApiErrorCode::UnknownMethod => UNSUPPORTED,
        _ => READ_FAILED,
    }
}
fn write_error(err: CallError) -> &'static str {
    match err {
        CallError::Api(e) => match e.code {
            ApiErrorCode::UnknownMethod => UNSUPPORTED,
            ApiErrorCode::Conflict => CHANGED,
            ApiErrorCode::Forbidden
            | ApiErrorCode::NotFound
            | ApiErrorCode::InvalidParams
            | ApiErrorCode::InvalidSettings
            | ApiErrorCode::Unavailable
            | ApiErrorCode::HelloRequired
            | ApiErrorCode::UnsupportedVersion => REFUSED,
            _ => UNKNOWN,
        },
        CallError::Offline | CallError::NotAllowed | CallError::Busy | CallError::TooLarge => {
            REFUSED
        }
        _ => UNKNOWN,
    }
}

impl SettingsWindow {
    fn incident_owner(&self, cx: &App) -> Option<Owner> {
        let Page::Bridge(id) = &self.page else {
            return None;
        };
        let s = Store::global(cx)?.read(cx);
        if !s.has_bridges_snapshot() || !s.can(Capability::Decide) {
            return None;
        }
        Owner::from(s.client().connection()?, id, s.bridges())
    }
    fn incident_current(&self, epoch: u64, cx: &App) -> bool {
        self.incident.epoch == epoch
            && self
                .incident
                .owner
                .as_ref()
                .is_some_and(|a| self.incident_owner(cx).is_some_and(|b| a.same(&b)))
    }

    pub(super) fn sync_incident(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let current = self.incident_owner(cx);
        let p = &mut self.incident;
        match (&p.owner, &current) {
            (None, None) => return,
            (Some(a), Some(b)) if a.same(b) => return,
            _ => {}
        }
        p.owner = current;
        p.disarm(
            if p.pending == Pending::Writing || p.note == Some(UNKNOWN) {
                UNKNOWN
            } else {
                CHANGED
            },
        );
        if p.editing() {
            // No automatic reads or writes into an open form after a gap.
            p.focus("incident-cancel", cx).focus(w, cx);
        } else {
            p.page = None;
            p.focus.clear();
            if let Some(owner) = &p.owner {
                if p.unsupported == Some(owner.socket) {
                    p.note = Some(UNSUPPORTED);
                } else {
                    p.note = None;
                    self.read_incident(Read::Load, w, cx);
                }
            }
        }
        cx.notify();
    }

    fn read_incident(&mut self, intent: Read, w: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let p = &mut self.incident;
        let Some(owner) = p.owner.clone() else { return };
        if p.pending != Pending::Idle || p.unsupported == Some(owner.socket) {
            return;
        }
        p.pending = Pending::Reading;
        p.epoch += 1;
        let epoch = p.epoch;
        if p.editing() {
            p.focus("incident-cancel", cx).focus(w, cx);
        }
        let get = GetIncidentSettings {
            bridge: owner.bridge.id.clone(),
        };
        let first = store.update(cx, |s, _| s.call(&get));
        cx.spawn_in(w, async move |this, cx| {
            let result = async {
                let first = first.await.map_err(read_error)?;
                get.check_result(&first).map_err(|_| READ_FAILED)?;
                if !source(&owner.bridge)
                    && first.saved.is_none()
                    && first.source != IncidentSourceState::Ready
                {
                    return Ok(first);
                }
                let list = this
                    .update_in(cx, |v, _, cx| {
                        v.incident_current(epoch, cx)
                            .then(|| store.update(cx, |s, _| s.call(&ListBridges {})))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                let list = list.await.map_err(read_error)?;
                if !Owner::from(owner.socket, &get.bridge, &list.bridges)
                    .is_some_and(|b| owner.same(&b))
                    || !owner.supports(&first)
                {
                    return Err(CHANGED);
                }
                let last = this
                    .update_in(cx, |v, _, cx| {
                        v.incident_current(epoch, cx)
                            .then(|| store.update(cx, |s, _| s.call(&get)))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                if last.await.map_err(read_error)? != first {
                    return Err(CHANGED);
                }
                Ok(first)
            }
            .await;
            this.update_in(cx, |v, w, cx| {
                if !v.incident_current(epoch, cx) {
                    return;
                }
                let p = &mut v.incident;
                p.pending = Pending::Idle;
                match result {
                    Err(note) => {
                        if note == UNSUPPORTED {
                            p.unsupported = Some(owner.socket);
                        }
                        p.disarm(note);
                    }
                    Ok(page) if p.editing() && p.page.as_ref() != Some(&page) => {
                        // A changed private registration can look identical.
                        // Do not rebase a draft or a removal onto a new ID.
                        if matches!(intent, Read::Load)
                            && let Some(e) = &mut p.editor
                        {
                            e.replaced = true;
                        }
                        p.disarm(CHANGED);
                    }
                    Ok(page) => match intent {
                        Read::Load => {
                            p.page = Some(page);
                            p.note = None;
                        }
                        Read::Review(call) | Read::Save(call)
                            if !p.editor.as_ref().is_some_and(|e| match &e.fields {
                                Some(fields) => fields.change(&page, cx).as_ref() == Ok(&call),
                                None => page.check_change(&call).is_ok(),
                            }) =>
                        {
                            p.disarm(CHANGED)
                        }
                        Read::Review(call) => {
                            if let Some(e) = &mut p.editor {
                                e.reviewed = Some(call);
                                e.scroll = ScrollHandle::new();
                                p.epoch += 1;
                                p.focus("incident-cancel", cx).focus(w, cx);
                            }
                        }
                        Read::Save(call) => {
                            if p.editor.as_ref().and_then(|e| e.reviewed.as_ref()) == Some(&call)
                                && w.has_active_dialog(cx)
                            {
                                v.write_incident(call, page, w, cx);
                            }
                        }
                    },
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn write_incident(
        &mut self,
        call: ApplyIncidentSettings,
        before: IncidentSettings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let p = &mut self.incident;
        p.pending = Pending::Writing;
        p.epoch += 1;
        let epoch = p.epoch;
        let answer = store.update(cx, |s, _| s.call(&call));
        cx.spawn_in(w, async move |this, cx| {
            let result = answer.await;
            this.update_in(cx, |v, w, cx| {
                if !v.incident_current(epoch, cx) {
                    return;
                }
                let p = &mut v.incident;
                let note = match result {
                    Ok(after)
                        if call.check_result(&after).is_ok()
                            && after.ask == before.ask
                            && after.source == before.source
                            && after.channels == before.channels
                            && after.scopes == before.scopes =>
                    {
                        p.page = Some(after);
                        p.pending = Pending::Idle;
                        v.close_incident(w, cx);
                        return;
                    }
                    Ok(_) => UNKNOWN,
                    Err(err) => write_error(err),
                };
                if note == UNSUPPORTED {
                    p.unsupported = p.owner.as_ref().map(|o| o.socket);
                }
                p.disarm(note);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
