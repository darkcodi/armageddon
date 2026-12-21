//! Agent UI primitives (session transcript, ask bar, live terminal handover, formatting helpers)
//! retained for Wave 3 Part 2's Workstream Split View.

pub(crate) mod ask;
pub(crate) mod data;
#[cfg(test)]
mod fixtures;
pub(crate) mod list;
pub(crate) mod live;
pub(crate) mod live_view;
pub(crate) mod session;
#[cfg(test)]
mod tests;
pub(crate) mod transcript;
pub(crate) mod words;

use crate::api::{client::CallError, store::Store};
use crate::ui::ButtonState;
use armageddon_proto::local_api::{
    Capability, SessionId, Topic,
    agents::{SessionBrief, SessionState},
};
use gpui::App;

pub(crate) fn state(busy: bool, allowed: bool) -> ButtonState {
    if busy {
        ButtonState::Busy
    } else if allowed {
        ButtonState::Ready
    } else {
        ButtonState::Disabled
    }
}

pub(crate) fn error(e: &CallError) -> String {
    match e {
        CallError::Api(e) if e.code == armageddon_proto::local_api::ApiErrorCode::Unavailable => {
            "The session isn't available. Try again".into()
        }
        _ => crate::api::words::call_error(e).into(),
    }
}

pub(crate) fn automatic(_head: &SessionBrief) -> bool {
    false
}

pub(crate) fn restricted(_id: &SessionId, _cx: &App) -> bool {
    false
}

pub(crate) fn retryable(head: &SessionBrief) -> bool {
    matches!(head.state, SessionState::Failed { retry: true, .. })
}

pub(crate) fn ready(id: &SessionId, cap: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|store| {
        let s = store.read(cx);
        s.can(cap) && s.client().has_snapshot(&Topic::Agent(id.clone()))
    })
}
