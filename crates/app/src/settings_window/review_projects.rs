//! A directory belongs to one bridge registration. Neither the project ref
//! nor the local repository is inferred from a merge request or a checkout.
#[cfg(test)]
mod tests;
mod view;

use super::{Page, SettingsWindow, autonomy::same_setup_bridges};
use crate::api::{client::CallError, store::Store};
use armageddon_proto::{
    Ref,
    local_api::{
        ApiErrorCode, Bridge, BridgeStatus, Capability, agents::review::*, bridges::ListBridges,
    },
};
use gpui::{App, Context, Entity, FocusHandle, Window, prelude::*};
use gpui_component::{WindowExt as _, dialog::DialogId, input::InputState};
use std::collections::HashSet;

fn declares(b: &Bridge) -> bool {
    b.hello.as_ref().is_some_and(|h| {
        ["object", "change.diff"]
            .iter()
            .all(|k| h.request_kinds.iter().any(|r| r.kind.as_str() == *k))
            && h.action_kinds.iter().any(|a| {
                a.kind.as_str() == "change.comment"
                    && a.preconditions
                        .iter()
                        .any(|p| p.as_str() == "change_head_sha")
            })
    })
}

fn available(b: &Bridge) -> bool {
    b.enabled
        && matches!(
            b.status,
            BridgeStatus::Ok { .. } | BridgeStatus::Degraded { .. }
        )
        && declares(b)
}

fn same(a: &Bridge, b: &Bridge) -> bool {
    same_setup_bridges(std::slice::from_ref(a), std::slice::from_ref(b))
        && available(a) == available(b)
}

fn valid(page: &ReviewProjects, b: &Bridge) -> bool {
    let mut ids = HashSet::new();
    page.bridge == b.id
        && page.projects.len() <= MAX_REVIEW_PROJECTS
        && page
            .projects
            .iter()
            .all(|p| is_review_project(&p.project) && ids.insert(&p.id))
        && page
            .projects
            .windows(2)
            .all(|pair| pair[0].project.as_str() < pair[1].project.as_str())
}

// An acknowledged write must describe just the requested change.
fn applied(before: &ReviewProjects, after: &ReviewProjects, change: &ReviewProjectChange) -> bool {
    if before.revision == after.revision {
        return false;
    }
    match change {
        ReviewProjectChange::Connect { project, directory } => {
            after.projects.len() == before.projects.len() + 1
                && after
                    .projects
                    .iter()
                    .any(|p| &p.project == project && &p.directory == directory)
                && after
                    .projects
                    .iter()
                    .filter(|p| &p.project != project)
                    .eq(&before.projects)
        }
        ReviewProjectChange::Disconnect { project, id } => {
            before.projects.len() == after.projects.len() + 1
                && before
                    .projects
                    .iter()
                    .filter(|p| &p.project != project || &p.id != id)
                    .eq(&after.projects)
        }
    }
}

#[derive(Default, PartialEq)]
enum Pending {
    #[default]
    Idle,
    Read,
    Check,
    Write,
}

#[derive(Default)]
pub(super) struct Projects {
    owner: Option<(u64, Bridge)>,
    epoch: u64,
    pending: Pending,
    snapshot: Option<ReviewProjects>,
    unsupported: Option<u64>,
    note: Option<&'static str>,
    editor: Option<Editor>,
    focus: std::collections::HashMap<String, FocusHandle>,
}

struct Editor {
    dialog: DialogId,
    source: Bridge,
    fields: Option<[Entity<InputState>; 2]>,
    change: Option<ReviewProjectChange>,
    cancel: FocusHandle,
    submit: FocusHandle,
    error: Option<&'static str>,
    replaced: bool,
}

const READ_FAILED: &str = "Couldn’t load the project list.";
const REFUSED: &str =
    "The daemon refused this change. Reload and check the project and bare repository.";
const CHANGED: &str = "Review projects changed. Reload and check the connection again.";
const UNKNOWN: &str = "The change may have gone through. Reload to check the project list.";
const UNSUPPORTED: &str = "This daemon doesn’t support review projects.";

fn failure(e: CallError) -> &'static str {
    match e {
        CallError::Api(e) if e.code == ApiErrorCode::UnknownMethod => UNSUPPORTED,
        _ => READ_FAILED,
    }
}

impl Projects {
    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    fn disarm(&mut self, note: &'static str) {
        self.note = Some(note);
        self.pending = Pending::Idle;
        self.epoch += 1;
        if let Some(editor) = self.editor.as_mut() {
            editor.change = None;
            editor.error = None;
        }
    }

    fn ready(&self) -> bool {
        self.note.is_none() && self.snapshot.is_some() && self.pending == Pending::Idle
    }
}

impl SettingsWindow {
    fn project_source<'a>(&self, cx: &'a App) -> Option<(u64, &'a Bridge)> {
        let Page::Bridge(id) = &self.page else {
            return None;
        };
        let store = Store::global(cx)?;
        let s = store.read(cx);
        let connection = s.client().connection()?;
        if !s.has_bridges_snapshot() || !s.can(Capability::Decide) {
            return None;
        }
        let mut matches = s.bridges().iter().filter(|b| &b.id == id);
        let b = matches.next()?;
        if matches.next().is_some() || matches!(b.status, BridgeStatus::Removing { .. }) {
            return None;
        }
        Some((connection, b))
    }

    fn project_current(&self, epoch: u64, cx: &App) -> bool {
        self.projects.epoch == epoch
            && self.projects.owner.as_ref().is_some_and(|(socket, b)| {
                self.project_source(cx)
                    .is_some_and(|(c, current)| *socket == c && same(b, current))
            })
    }

    pub(super) fn sync_projects(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let owner = self.project_source(cx);
        let p = &mut self.projects;
        match (&owner, &p.owner) {
            (None, None) => return,
            (Some((c, b)), Some((old, a))) if c == old && same(a, b) => return,
            _ => {}
        }
        p.snapshot = None;
        p.focus.clear();
        p.owner = owner.map(|(c, b)| (c, b.clone()));
        p.disarm(if p.pending == Pending::Write || p.note == Some(UNKNOWN) {
            UNKNOWN
        } else {
            CHANGED
        });
        if let Some(editor) = &mut p.editor {
            if let Some((_, b)) = &p.owner
                && !same(&editor.source, b)
            {
                editor.replaced = true;
            }
            // Keep typed values visible for recovery. Never attach a draft to
            // another registration or re-arm a confirmation on reconnect.
            editor.cancel.focus(w, cx);
            return;
        }
        if let Some((c, _)) = &p.owner {
            if p.unsupported == Some(*c) {
                p.note = Some(UNSUPPORTED)
            } else {
                p.note = None;
                self.read_projects(None, w, cx)
            }
        }
    }

    // Bracket the declaration both on display and on explicit confirmation.
    // The daemon checks the same revision again when applying the change.
    fn read_projects(
        &mut self,
        change: Option<ReviewProjectChange>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let p = &mut self.projects;
        let Some((socket, b)) = p.owner.clone() else {
            return;
        };
        if p.pending != Pending::Idle || p.unsupported == Some(socket) {
            return;
        }
        p.epoch += 1;
        let epoch = p.epoch;
        p.pending = if change.is_some() {
            Pending::Check
        } else {
            Pending::Read
        };
        // Reload can be cancelled. Keep the refusal (and the stale list
        // disabled) until a fresh pair of reads actually succeeds.
        if let Some(e) = &p.editor {
            e.cancel.focus(w, cx);
        }
        let get = GetReviewProjects {
            bridge: b.id.clone(),
        };
        let first = store.update(cx, |s, _| s.call(&get));
        cx.spawn_in(w, async move |this, cx| {
            let result = async {
                let first = first.await.map_err(failure)?;
                if !valid(&first, &b) {
                    return Err(CHANGED);
                }
                let list = this
                    .update_in(cx, |v, _, cx| {
                        v.project_current(epoch, cx)
                            .then(|| store.update(cx, |s, _| s.call(&ListBridges {})))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                let list = list.await.map_err(failure)?;
                let mut rows = list.bridges.iter().filter(|a| a.id == b.id);
                if !rows.next().is_some_and(|a| same(a, &b)) || rows.next().is_some() {
                    return Err(CHANGED);
                }
                let last = this
                    .update_in(cx, |v, _, cx| {
                        v.project_current(epoch, cx)
                            .then(|| store.update(cx, |s, _| s.call(&get)))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                if last.await.map_err(failure)? != first {
                    return Err(CHANGED);
                }
                Ok(first)
            }
            .await;
            this.update_in(cx, |v, w, cx| {
                if !v.project_current(epoch, cx) {
                    return;
                }
                let p = &mut v.projects;
                p.pending = Pending::Idle;
                match result {
                    Err(note) => {
                        if note == UNSUPPORTED {
                            p.unsupported = Some(socket)
                        }
                        p.disarm(note);
                    }
                    Ok(page) if let Some(change) = change => {
                        if p.snapshot.as_ref() == Some(&page) {
                            v.apply_project(page, change, w, cx)
                        } else {
                            p.disarm(CHANGED)
                        }
                    }
                    Ok(page) => {
                        p.snapshot = Some(page);
                        p.note = None;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn apply_project(
        &mut self,
        before: ReviewProjects,
        change: ReviewProjectChange,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let p = &mut self.projects;
        let Some((socket, b)) = p.owner.clone() else {
            return;
        };
        let call = ApplyReviewProject {
            bridge: b.id.clone(),
            revision: before.revision.clone(),
            change,
        };
        p.pending = Pending::Write;
        let epoch = p.epoch;
        let answer = store.update(cx, |s, _| s.call(&call));
        cx.spawn_in(w, async move |this, cx| {
            let result = answer.await;
            this.update_in(cx, |v, w, cx| {
                if !v.project_current(epoch, cx) {
                    return;
                }
                let p = &mut v.projects;
                match result {
                    Ok(after) if valid(&after, &b) && applied(&before, &after, &call.change) => {
                        p.snapshot = Some(after);
                        p.pending = Pending::Idle;
                        v.close_project(w, cx);
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::UnknownMethod => {
                        p.unsupported = Some(socket);
                        p.disarm(UNSUPPORTED);
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::Conflict => p.disarm(CHANGED),
                    // Only definite refusals rule out a commit. An internal
                    // failure or a code we don't know requires a fresh read.
                    Err(CallError::Api(e))
                        if matches!(
                            e.code,
                            ApiErrorCode::Forbidden
                                | ApiErrorCode::NotFound
                                | ApiErrorCode::InvalidParams
                                | ApiErrorCode::Unavailable
                                | ApiErrorCode::InvalidSettings
                                | ApiErrorCode::HelloRequired
                                | ApiErrorCode::UnsupportedVersion
                        ) =>
                    {
                        p.disarm(REFUSED)
                    }
                    _ => p.disarm(UNKNOWN),
                }
                cx.notify()
            })
            .ok();
        })
        .detach();
    }
}
