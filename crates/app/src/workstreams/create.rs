//! One dialog owns its search pages, explicit selections and submission key.
//! A lost acknowledgement freezes the exact request until Retry or Cancel.
use super::*;
use crate::shell::Shell;
use armageddon_proto::local_api::{
    ApiErrorCode,
    search::{RefHit, SearchHits, SearchQuery, Section, picker_url},
};
use gpui::{Focusable as _, Task, WeakEntity};
use gpui_component::{
    WindowExt as _,
    dialog::DialogId,
    input::{InputEvent, InputState, TextareaState},
};

mod view;

fn connection(cx: &App) -> Option<u64> {
    let store = Store::global(cx)?;
    let client = store.read(cx).client();
    if !client.can(Capability::Operate) || !client.can(Capability::Read) {
        return None;
    }
    version(cx).map(|v| v.connection)
}

pub(crate) fn can_create(cx: &App) -> bool {
    connection(cx).is_some()
}

pub(crate) fn open(shell: WeakEntity<Shell>, w: &mut Window, cx: &mut App) {
    if !can_create(cx) {
        return;
    }
    let form = cx.new(|cx| Create::new(shell, w, cx));
    let view = form.clone();
    let id = w.open_dialog(cx, move |dialog, _, cx| {
        let t = cx.theme();
        dialog
            .keyboard(false)
            .centered()
            .w(px(680.))
            .p_0()
            .border_0()
            .rounded(px(14.))
            .bg(t.popover)
            .shadow(crate::dialogs::shadow(t.mode.is_dark()))
            .close_button(false)
            .overlay_closable(false)
            .child(view.clone())
    });
    form.update(cx, |v, cx| {
        v.dialog = Some(id);
        v.title.focus_handle(cx).focus(w, cx);
    });
}

struct Selection {
    link: WorkstreamLink,
    // Replay this local read before creating. Never turn a label into a lookup.
    query: SearchQuery,
}
#[derive(Default)]
struct Picker {
    epoch: u64,
    task: Option<Task<()>>,
    page: Option<(SearchQuery, SearchHits)>,
    hint: Option<&'static str>,
}
impl Picker {
    fn clear(&mut self) {
        *self = Self {
            epoch: self.epoch.wrapping_add(1),
            ..Default::default()
        };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Checking,
    Sending,
}

// Health pushes don't change the identity behind a selected reference.
fn sources(cx: &App) -> Option<Accounts> {
    let store = Store::global(cx)?;
    let s = store.read(cx);
    let mut rows = accounts(cx)?;
    for b in s.bridges().iter().filter(|b| !b.enabled) {
        rows.remove(&b.id);
    }
    Some(rows)
}

struct Create {
    shell: WeakEntity<Shell>,
    dialog: Option<DialogId>,
    title: Entity<InputState>,
    goal: Entity<TextareaState>,
    folders: Entity<TextareaState>,
    query: Entity<InputState>,
    priority: Priority,
    segment: FocusHandle,
    cancel: FocusHandle,
    links: Vec<Selection>,
    picker: Picker,
    connection: Option<u64>,
    sources: Option<Accounts>,
    phase: Phase,
    retry: Option<CreateWorkstream>,
    error: Option<&'static str>,
    scroll: ScrollHandle,
}

impl Create {
    fn new(shell: WeakEntity<Shell>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let query =
            cx.new(|cx| InputState::new(w, cx).placeholder("Paste a URL or a key like PAY-42"));
        cx.subscribe(&query, |v, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) && !v.locked() {
                v.find(None, cx);
            }
        })
        .detach();
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |v, _, cx| {
                let current = connection(cx);
                let sources = sources(cx);
                if current != v.connection || sources != v.sources {
                    v.connection = current;
                    v.sources = sources;
                    if v.phase != Phase::Sending {
                        v.picker.clear();
                        if !v.locked() {
                            v.error = Some("Sources changed. Check the links before creating.");
                        }
                    }
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            shell,
            dialog: None,
            title: cx.new(|cx| InputState::new(w, cx)),
            goal: cx.new(|cx| {
                TextareaState::new(w, cx)
                    .auto_grow(2, 3)
                    .placeholder("What does done look like?")
            }),
            folders: cx.new(|cx| {
                TextareaState::new(w, cx)
                    .auto_grow(1, 3)
                    .placeholder("/abs/path/to/repo (one per line, optional)")
            }),
            query,
            priority: Priority::Normal,
            segment: cx.focus_handle().tab_stop(true),
            cancel: cx.focus_handle().tab_stop(true),
            links: vec![],
            picker: Picker::default(),
            connection: connection(cx),
            sources: sources(cx),
            phase: Phase::Idle,
            retry: None,
            error: None,
            scroll: ScrollHandle::new(),
        }
    }

    fn locked(&self) -> bool {
        self.phase != Phase::Idle || self.retry.is_some()
    }
    fn current(&self, epoch: u64, cx: &App) -> bool {
        self.dialog.is_some()
            && self.picker.epoch == epoch
            && self.connection.is_some()
            && self.connection == connection(cx)
            && self.sources == sources(cx)
    }

    fn find(&mut self, before: Option<Cursor>, cx: &mut Context<Self>) {
        self.picker.clear();
        cx.notify();
        if self.locked() || !self.current(self.picker.epoch, cx) {
            return;
        }
        let query = SearchQuery {
            text: self.query.read(cx).value().to_string(),
            section: Some(Section::Refs),
            before,
            limit: Some(3),
            ..Default::default()
        };
        if query.text.trim().is_empty() {
            return;
        }
        if query.check().is_err() || query.text.chars().any(armageddon_proto::text::is_escaped) {
            self.picker.hint = Some("Use a key or a web URL without credentials.");
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let epoch = self.picker.epoch;
        self.picker.hint = Some("Searching…");
        self.picker.task = Some(cx.spawn(async move |this, cx| {
            if query.before.is_none() {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(160))
                    .await;
            }
            let Ok(Some(answer)) = this.update(cx, |v, cx| {
                v.current(epoch, cx)
                    .then(|| store.update(cx, |s, _| s.call(&query)))
            }) else {
                return;
            };
            let reply = answer.await;
            this.update(cx, |v, cx| {
                if !v.current(epoch, cx) || v.query.read(cx).value() != query.text {
                    return;
                }
                match reply {
                    Ok(mut hits) => {
                        hits.refs.retain(|r| {
                            r.r#ref
                                .as_str()
                                .strip_prefix("url:")
                                .is_none_or(|url| picker_url(url).is_some())
                        });
                        hits.refs.truncate(query.limit() as usize);
                        v.picker.hint = hits
                            .refs
                            .is_empty()
                            .then_some("No matching local references.");
                        v.picker.page = Some((query, hits));
                    }
                    Err(_) => v.picker.hint = Some("Couldn’t search. Edit the query to try again."),
                }
                cx.notify();
            })
            .ok();
        }));
    }
    fn available(&self, hit: &RefHit) -> bool {
        hit.link_revision.is_some()
            && self.links.len() < MAX_LINKS
            && !self.links.iter().any(|l| l.link.r#ref == hit.r#ref)
    }
    fn choose(&mut self, epoch: u64, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.locked() || !self.current(epoch, cx) {
            return;
        }
        let Some((q, hits)) = &self.picker.page else {
            return;
        };
        let Some(hit) = hits.refs.get(i).filter(|hit| self.available(hit)) else {
            return;
        };
        let Some(link) = hit.workstream_link() else {
            return;
        };
        if self.query.read(cx).value() != q.text {
            return;
        }
        self.links.push(Selection {
            link,
            query: q.clone(),
        });
        self.picker.clear();
        self.query.update(cx, |q, cx| q.set_value("", w, cx));
        self.query.focus_handle(cx).focus(w, cx);
        self.error = None;
        cx.notify();
    }

    fn request(&self, cx: &App) -> Result<CreateWorkstream, &'static str> {
        if let Some(retry) = &self.retry {
            return Ok(retry.clone());
        }
        if !self.query.read(cx).value().trim().is_empty() {
            return Err("Choose a local reference or clear the search.");
        }
        let mut bytes = [0u8; 16];
        const RANDOM: &str = "Couldn’t prepare this workstream. Try again.";
        getrandom::fill(&mut bytes).map_err(|_| RANDOM)?;
        let goal = self.goal.read(cx).value().to_string();
        let folders: Vec<String> = self
            .folders
            .read(cx)
            .value()
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let req = CreateWorkstream {
            key: format!("{:032x}", u128::from_be_bytes(bytes))
                .try_into()
                .map_err(|_| RANDOM)?,
            title: self.title.read(cx).value().to_string(),
            goal: (!goal.is_empty()).then_some(goal),
            priority: self.priority,
            folders,
            links: self.links.iter().map(|l| l.link.clone()).collect(),
        };
        req.check()
            .map_err(|problems| match problems.first().map(|p| p.path.as_str()) {
                Some("title") => "Enter a title on one line, up to 200 characters.",
                Some("goal") => "Use plain text for the goal, up to 500 characters.",
                Some(p) if p.starts_with("folders") => {
                    "Each write folder must be a unique absolute path."
                }
                _ => "Check the selected links.",
            })?;
        Ok(req)
    }

    fn close(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Sending
            && let Some(id) = self.dialog.take()
        {
            self.picker.clear();
            w.close_dialog_by_id(id, cx);
        }
    }

    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Idle
            || !self.current(self.picker.epoch, cx)
            || !w.is_window_active()
        {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let request = match self.request(cx) {
            Ok(req) => req,
            Err(msg) => {
                self.error = Some(msg);
                cx.notify();
                return;
            }
        };
        self.phase = Phase::Checking;
        // A disabled input no longer receives Escape. Keep the cancellation
        // key in the dialog for the entire local review.
        self.cancel.focus(w, cx);
        self.disable_fields(true, cx);
        self.error = None;
        self.picker.clear();
        let epoch = self.picker.epoch;
        cx.notify();
        // One bounded page per selection, at most MAX_LINKS. The writer
        // checks the same link revisions atomically with insertion.
        let pages = self
            .links
            .iter()
            .map(|l| l.query.clone())
            .collect::<Vec<_>>();
        cx.spawn_in(w, async move |this, cx| {
            let mut valid = true;
            for (query, link) in pages.iter().zip(&request.links) {
                let Ok(Some(read)) = this.update_in(cx, |v, _, cx| {
                    v.current(epoch, cx)
                        .then(|| store.update(cx, |s, _| s.call(query)))
                }) else {
                    break;
                };
                if !read.await.is_ok_and(|hits| {
                    hits.refs
                        .iter()
                        .any(|h| h.workstream_link().as_ref() == Some(link))
                }) {
                    valid = false;
                    break;
                }
            }
            let Ok(Some(answer)) = this.update_in(cx, |v, w, cx| {
                if !v.current(epoch, cx) || !w.is_window_active() || !valid {
                    v.phase = Phase::Idle;
                    v.disable_fields(v.retry.is_some(), cx);
                    v.error = Some(if !valid {
                        "A link changed or couldn’t be checked. Review it again."
                    } else {
                        "Review the workstream again before creating."
                    });
                    cx.notify();
                    return None;
                }
                v.phase = Phase::Sending;
                cx.notify();
                Some(store.update(cx, |s, _| s.call(&request)))
            }) else {
                return;
            };
            let result = answer.await;
            this.update_in(cx, |v, w, cx| {
                v.phase = Phase::Idle;
                match result {
                    Ok(head) if v.current(epoch, cx) => {
                        v.close(w, cx);
                        v.shell.update(cx, |s, cx| s.created(head.id, w, cx)).ok();
                    }
                    Err(ref e) if v.retry.is_none() && refused(e) => {
                        v.disable_fields(false, cx);
                        v.error = Some(match e {
                            CallError::Api(e) if e.code == ApiErrorCode::Conflict => {
                                "A link changed. Remove it and choose it again."
                            }
                            _ => call_error(e),
                        });
                    }
                    _ => {
                        v.retry = Some(request);
                        v.error = Some("Creation unconfirmed. Retry sends the same request.");
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn disable_fields(&self, disabled: bool, cx: &mut Context<Self>) {
        for input in [&self.title, &self.query] {
            input.update(cx, |s, cx| s.set_disabled(disabled, cx));
        }
        self.goal.update(cx, |s, cx| s.set_disabled(disabled, cx));
        self.folders
            .update(cx, |s, cx| s.set_disabled(disabled, cx));
    }
}

// An internal error can also mean the client couldn't decode a success.
fn refused(e: &CallError) -> bool {
    match e {
        CallError::Disconnected | CallError::Timeout => false,
        CallError::Api(e) => matches!(
            e.code,
            ApiErrorCode::InvalidParams
                | ApiErrorCode::Conflict
                | ApiErrorCode::Forbidden
                | ApiErrorCode::UnknownMethod
                | ApiErrorCode::NotFound
        ),
        _ => true,
    }
}
