//! Workstreams module: creation modal, full Option B Workstream Split View, and shared helpers.

mod agents_tab;
mod chat;
pub(crate) mod create;
mod folders;
mod header;
mod inbox_tab;
mod notes_tab;
mod promises;
pub(crate) mod split;
#[cfg(test)]
mod tests;
mod tools;
mod words;

pub(crate) use words::state as state_label;

use crate::api::{client::CallError, store::Store, words::call_error};
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, button, text};
use armageddon_proto::local_api::{Capability, Cursor, Topic, workstreams::*};
use armageddon_proto::{BridgeId, OpaqueId, Timestamp};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) connection: u64,
    pub(crate) sequence: u64,
}

// Ignore heartbeats and unrelated bridges. A changed registration or account
// invalidates stale selections.
pub(crate) type Accounts = std::collections::HashMap<BridgeId, (Timestamp, Option<OpaqueId>)>;

pub(crate) fn account(b: &armageddon_proto::local_api::Bridge) -> (Timestamp, Option<&OpaqueId>) {
    let id = b
        .hello
        .as_ref()
        .and_then(|h| h.account.as_ref())
        .map(|a| &a.id);
    (b.registered_at, id)
}

pub(crate) fn accounts(cx: &App) -> Option<Accounts> {
    let store = Store::global(cx)?;
    let s = store.read(cx);
    s.has_bridges_snapshot().then(|| {
        s.bridges()
            .iter()
            .map(|b| {
                let (at, id) = account(b);
                (b.id.clone(), (at, id.cloned()))
            })
            .collect()
    })
}

pub(crate) fn version(cx: &App) -> Option<Version> {
    let store = Store::global(cx)?;
    let c = store.read(cx).client();
    if !c.has_snapshot(&Topic::Workstreams) {
        return None;
    }
    Some(Version {
        connection: c.connection()?,
        sequence: c.seq(&Topic::Workstreams)?,
    })
}
