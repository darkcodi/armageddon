//! Ask's local command never enters the conversation. The review belongs
//! to one visit. A write and its proof outlive both the visit and socket.
use super::*;
use crate::clock::Clock;
use armageddon_proto::{
    OpaqueId, Timestamp,
    local_api::{
        DeferralId,
        proposals::{
            DeferSuggestions, DeferralStatus, GetSuggestionDeferral, PreviewDeferSuggestions,
            Suggestion, SuggestionItem, SuggestionPreview, SuggestionReceipt, UndoDefer,
        },
    },
};
use gpui::Task;
mod view;

const COMMAND: &str = "Defer the suggestions until Monday";
const CHANGED: &str = "The suggestions or deadline changed. Review again.";
const UNAVAILABLE: &str = "Couldn’t load all suggestions. Nothing was deferred.";
const UNCERTAIN: &str = "Couldn’t confirm the change. Check its receipt.";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    visit: u64,
    connection: u64,
    inbox: u64,
}

impl Panel {
    fn version(&self, cx: &App) -> Option<Version> {
        self.access(Capability::Operate, cx)
    }

    // Recovery only reads the result of a prior write. Losing Operate
    // disables both writes but needn't hide the outcome from a reader.
    fn receipt_version(&self, cx: &App) -> Option<Version> {
        if self.local.pending.is_some() {
            self.access(Capability::Read, cx)
        } else {
            self.version(cx)
        }
    }

    fn access(&self, capability: Capability, cx: &App) -> Option<Version> {
        let s = Store::global(cx)?.read(cx);
        let connection = s.client().connection()?;
        let inbox = s.inbox()?.mark();
        (self.open
            && s.client().has_snapshot(&Topic::Inbox)
            && s.can(capability)
            && self.read.connection == Some(connection))
        .then_some(Version {
            visit: self.visit,
            connection,
            inbox,
        })
    }

    pub(super) fn local_command(&self, cx: &App) -> bool {
        !self.sending && self.pending.is_none() && self.input.read(cx).value().as_str() == COMMAND
    }

    pub(super) fn command_note(&self, cx: &App) -> Option<&'static str> {
        if self.version(cx).is_none() {
            Some("Connect with Operate access to defer suggestions.")
        } else if self.working(cx) {
            Some("Wait for the current turn to finish.")
        } else if self.local.pending.is_some() {
            Some("Check or dismiss the previous result first.")
        } else {
            None
        }
    }

    pub(super) fn can_preview(&self, cx: &App) -> bool {
        self.local_command(cx) && self.evidence.is_none() && self.command_note(cx).is_none()
    }
}

struct Review {
    version: Version,
    result: Option<Result<SuggestionPreview, &'static str>>,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

enum Write {
    Apply(OpaqueId, SuggestionPreview),
    Undo(SuggestionReceipt),
}

fn same_group(a: &SuggestionReceipt, b: &SuggestionReceipt) -> bool {
    a.id == b.id && a.at == b.at && a.until == b.until && a.items == b.items
}

impl Write {
    fn matches(&self, r: &SuggestionReceipt) -> bool {
        match self {
            Self::Apply(_, preview) => preview.until == r.until && preview.items == r.items,
            Self::Undo(previous) => same_group(previous, r),
        }
    }
}

#[derive(Default)]
pub(super) struct Local {
    review: Option<Review>,
    generation: u64,
    receipt: Option<SuggestionReceipt>,
    // A write is never repeated. Once its reply is lost, only an exact
    // read can settle it, even when another receipt looks identical.
    pending: Option<Write>,
    writing: bool,
    // Dismiss is window-local. A later open must not rediscover the
    // dismissed operation by silently falling back to the latest receipt.
    dismissed: bool,
    notice: Option<&'static str>,
    verified: Option<Version>,
    lookup: Option<Task<()>>,
    expiry: Option<Task<()>>,
}

impl Local {
    // A deliberate new question can coexist with a lost receipt. A
    // prefill or a second local operation must not take its place.
    pub(super) fn blocks_question(&self) -> bool {
        self.reviewing() || self.writing
    }
    pub(super) fn blocks_turn(&self) -> bool {
        self.reviewing() || self.pending.is_some()
    }
    pub(super) fn reviewing(&self) -> bool {
        self.review.is_some()
    }

    pub(super) fn leave(&mut self) {
        self.generation += 1;
        self.review = None;
        self.lookup = None;
        self.verified = None;
        self.expiry = None;
    }

    fn query(&self) -> GetSuggestionDeferral {
        let mut q = GetSuggestionDeferral::default();
        match &self.pending {
            Some(Write::Apply(key, _)) => q.key = Some(key.clone()),
            Some(Write::Undo(r)) => q.id = Some(r.id.clone()),
            None => q.id = self.receipt.as_ref().map(|r| r.id.clone()),
        }
        q
    }

    fn matches(&self, r: &SuggestionReceipt) -> bool {
        r.check().is_ok()
            && match &self.pending {
                Some(write) => write.matches(r),
                None => self.receipt.as_ref().is_none_or(|last| same_group(last, r)),
            }
    }

    fn confirmed(
        &mut self,
        r: SuggestionReceipt,
        version: Option<Version>,
        cx: &mut Context<Shell>,
    ) {
        self.pending = None;
        self.notice = None;
        self.verified = version;
        if self.review.is_none() && r.status == DeferralStatus::Active {
            self.wake_at(r.until, cx);
        }
        self.receipt = Some(r);
    }

    fn resolve_write(
        &mut self,
        reply: Result<SuggestionReceipt, CallError>,
        sent: Version,
        current: Option<Version>,
        cx: &mut Context<Shell>,
    ) {
        self.writing = false;
        let undo = matches!(self.pending, Some(Write::Undo(_)));
        match reply {
            Ok(r) if self.matches(&r) && (!undo || r.status != DeferralStatus::Active) => {
                self.confirmed(r, current.filter(|v| *v == sent), cx);
            }
            Err(e)
                if compose::refused(&e)
                    || matches!(&e, CallError::Api(a) if a.code == ApiErrorCode::UnknownMethod) =>
            {
                self.pending = None;
                self.notice = Some(match e {
                    CallError::Api(a) if a.code == ApiErrorCode::UnknownMethod => {
                        "This daemon doesn’t support this change."
                    }
                    _ if undo => "Couldn’t undo the deferral. Check its receipt.",
                    CallError::Api(a) if a.code == ApiErrorCode::Conflict => CHANGED,
                    _ => "Couldn’t defer the suggestions. Nothing was deferred.",
                });
                self.verified = current;
            }
            _ => self.notice = Some(UNCERTAIN),
        }
    }

    fn wake_at(&mut self, until: Timestamp, cx: &mut Context<Shell>) {
        let now = Clock::current(cx);
        let Ok(delay) = std::time::Duration::try_from(until.as_jiff().duration_since(now)) else {
            return;
        };
        self.expiry = Some(cx.spawn(async move |s, cx| {
            cx.background_executor().timer(delay).await;
            let _ = s.update(cx, |_, cx| cx.notify());
        }));
    }
}

impl Shell {
    pub(super) fn cancel_deferral(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.ask.as_mut().filter(|p| p.open && p.local.reviewing()) else {
            return false;
        };
        p.local.review = None;
        p.local.generation += 1;
        if let Some(r) = &p.local.receipt {
            p.local.wake_at(r.until, cx);
        }
        p.input.focus_handle(cx).focus(w, cx);
        cx.notify();
        true
    }

    /// Called only for a submit in the composer, before deciding whether
    /// a model can answer. No selection, reply or transcript is inspected.
    pub(super) fn local_submission(
        &mut self,
        retry: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(p) = self.ask.as_mut() else {
            return false;
        };
        if p.local.reviewing() {
            return true;
        }
        if retry || !p.local_command(cx) {
            return false;
        }
        if !p.can_preview(cx) || p.held {
            return true;
        }
        let (Some(store), Some(version)) = (Store::global(cx), p.version(cx)) else {
            return true;
        };
        p.route += 1;
        p.local.generation += 1;
        let generation = p.local.generation;
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        p.local.review = Some(Review {
            version,
            result: None,
            scroll: ScrollHandle::new(),
            focus,
        });
        let read = store.update(cx, |s, _| s.call(&PreviewDeferSuggestions {}));
        cx.spawn(async move |shell, cx| {
            let reply = read.await;
            let _ = shell.update(cx, |s, cx| {
                let Some(p) = s
                    .ask
                    .as_mut()
                    .filter(|p| p.open && p.local.generation == generation)
                else {
                    return;
                };
                let result = match reply {
                    Ok(v) if v.check().is_err() => Err(UNAVAILABLE),
                    Ok(v) if v.too_many => {
                        Err("Too many suggestions to defer together. Nothing was deferred.")
                    }
                    Ok(v) if v.items.is_empty() => Err("No pending suggestions."),
                    Ok(v) => {
                        p.local.wake_at(v.until, cx);
                        Ok(v)
                    }
                    Err(CallError::Api(e)) if e.code == ApiErrorCode::UnknownMethod => {
                        Err("This daemon doesn’t support deferring suggestions together.")
                    }
                    Err(_) => Err(UNAVAILABLE),
                };
                if let Some(review) = &mut p.local.review {
                    review.result = Some(result);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn confirm_deferral(&mut self, generation: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(p) = self
            .ask
            .as_mut()
            .filter(|p| p.can_preview(cx) && !p.held && p.local.generation == generation)
        else {
            return;
        };
        let Some(review) = &p.local.review else {
            return;
        };
        let Some(Ok(preview)) = &review.result else {
            return;
        };
        if Some(review.version) != p.version(cx) || preview.until.as_jiff() <= Clock::current(cx) {
            review.focus.focus(w, cx);
            cx.notify();
            return;
        }
        let mut bytes = [0; 16];
        let Some(key) = getrandom::fill(&mut bytes).ok().and_then(|_| {
            format!("{:032x}", u128::from_be_bytes(bytes))
                .try_into()
                .ok()
        }) else {
            if let Some(review) = &mut p.local.review {
                review.result = Some(Err("Couldn’t prepare the change."));
            }
            cx.notify();
            return;
        };
        let write = Write::Apply(key, preview.clone());
        p.local.review = None;
        p.input.update(cx, |i, cx| i.set_value("", w, cx));
        p.input.focus_handle(cx).focus(w, cx);
        self.write_deferral(write, cx);
    }

    fn undo_deferral(
        &mut self,
        id: &DeferralId,
        generation: u64,
        verified: Option<Version>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(p) = self.ask.as_ref().filter(|p| {
            !p.held && p.local.generation == generation && p.local.verified == verified
        }) else {
            return;
        };
        let Some(r) = p.undoable(cx).filter(|r| &r.id == id) else {
            cx.notify();
            return;
        };
        p.input.focus_handle(cx).focus(w, cx);
        self.write_deferral(Write::Undo(r.clone()), cx);
    }

    fn write_deferral(&mut self, write: Write, cx: &mut Context<Self>) {
        let (Some(store), Some(p)) = (Store::global(cx), self.ask.as_mut()) else {
            return;
        };
        if p.local.pending.is_some() {
            return;
        }
        let Some(version) = p.version(cx) else { return };
        let request = store.update(cx, |s, _| match &write {
            Write::Apply(key, preview) => {
                futures::future::Either::Left(s.call(&DeferSuggestions {
                    key: key.clone(),
                    revision: preview.revision.clone(),
                    until: preview.until,
                }))
            }
            Write::Undo(r) => {
                futures::future::Either::Right(s.call(&UndoDefer { id: r.id.clone() }))
            }
        });
        let local = &mut p.local;
        p.route += 1;
        local.generation += 1;
        local.dismissed = false;
        local.pending = Some(write);
        local.writing = true;
        local.lookup = None;
        local.notice = None;
        local.verified = None;
        cx.notify();
        cx.spawn(async move |shell, cx| {
            let reply = request.await;
            let _ = shell.update(cx, |s, cx| {
                let Some(p) = &mut s.ask else { return };
                p.local.resolve_write(reply, version, p.version(cx), cx);
                s.sync_deferral(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn recover_deferral(
        &mut self,
        generation: u64,
        dismiss: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(p) = self.ask.as_mut().filter(|p| {
            p.open
                && !p.held
                && !p.sending
                && p.pending.is_none()
                && p.evidence.is_none()
                && p.local.generation == generation
                && p.local.pending.is_some()
                && !p.local.writing
        }) else {
            return;
        };
        p.input.focus_handle(cx).focus(w, cx);
        if dismiss {
            // Dropping the lookup also retires any outstanding Check.
            p.local = Local {
                generation: generation + 1,
                dismissed: true,
                ..Local::default()
            };
        } else if p.local.lookup.is_none() {
            p.local.verified = None;
            self.sync_deferral(cx);
        }
        cx.notify();
    }

    /// A new visit can discover the last group. Once a group or a lost
    /// command is known, never substitute the latest for that operation.
    pub(super) fn sync_deferral(&mut self, cx: &mut Context<Self>) {
        let (Some(p), Some(store)) = (&mut self.ask, Store::global(cx)) else {
            return;
        };
        let Some(version) = p.receipt_version(cx) else {
            return;
        };
        let local = &mut p.local;
        if local.dismissed
            || local.writing
            || local.lookup.is_some()
            || local.verified.is_some_and(|v| {
                v == version
                    || (v.visit == version.visit
                        && local
                            .receipt
                            .as_ref()
                            .is_none_or(|r| r.status != DeferralStatus::Active))
            })
        {
            return;
        }
        let query = local.query();
        if query.check().is_err() {
            return;
        }
        let reply = store.update(cx, |s, _| s.call(&query));
        local.lookup = Some(cx.spawn(async move |shell, cx| {
            let result = reply.await;
            let _ = shell.update(cx, |s, cx| {
                let Some(p) = &mut s.ask else { return };
                let current = p.receipt_version(cx);
                let local = &mut p.local;
                if local.dismissed || local.query() != query {
                    return;
                }
                local.lookup = None;
                if current != Some(version) {
                    s.sync_deferral(cx);
                    return;
                }
                local.verified = current;
                match result {
                    Ok(response) if response.receipt.as_ref().is_some_and(|r| local.matches(r)) => {
                        if let Some(r) = response.receipt {
                            local.confirmed(r, current, cx);
                        }
                    }
                    _ if local.pending.is_some() || local.receipt.is_some() => {
                        local.notice = Some(UNCERTAIN)
                    }
                    _ => {}
                }
                cx.notify();
            });
        }));
    }
}

impl Panel {
    fn undoable(&self, cx: &App) -> Option<&SuggestionReceipt> {
        let l = &self.local;
        let r = l.receipt.as_ref()?;
        (l.pending.is_none()
            && !l.reviewing()
            && l.notice.is_none()
            && l.lookup.is_none()
            && self.evidence.is_none()
            && self.pending.is_none()
            && !self.sending
            && l.verified == Some(self.version(cx)?)
            && r.status == DeferralStatus::Active
            && r.until.as_jiff() > Clock::current(cx))
        .then_some(r)
    }
}
