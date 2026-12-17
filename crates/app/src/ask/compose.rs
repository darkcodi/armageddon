use super::*;

pub(super) enum Submit {
    Question,
    Walkthrough,
    Retry,
}

pub(super) const WALK_TEXT: &str = "Walk me through";

impl Panel {
    pub(super) fn working(&self, cx: &App) -> bool {
        self.read
            .current(cx)
            .is_some_and(|a| matches!(a.head.state, SessionState::Working { .. }))
    }
    pub(super) fn blocked(&self, cx: &App) -> Option<&'static str> {
        if self.local.blocks_question() {
            return Some("Finish the local change first.");
        }
        let Some(store) = Store::global(cx) else {
            return Some("Ask is unavailable.");
        };
        let s = store.read(cx);
        let Some(connection) = s.client().connection() else {
            return Some("Offline");
        };
        if self.unsupported == Some(connection) {
            return Some("Ask is unavailable on this daemon.");
        }
        if self.read.error.is_some() {
            return self.read.error;
        }
        if self.read.connection != Some(connection) || !self.read.discovered {
            return Some("Connecting…");
        }
        if self.read.session.is_some() {
            let Some(page) = self.read.current(cx) else {
                return Some("Loading conversation…");
            };
            match page.head.state {
                SessionState::Live { .. } => return Some("This session is live."),
                SessionState::NeedsYou { .. } => {
                    return Some("A decision is waiting in the Inbox.");
                }
                SessionState::Queued { .. } => return Some("Queued"),
                _ => {}
            }
        }
        if !s.can(Capability::Decide) {
            return Some("Read only");
        }
        if self.sending {
            return Some("Sending…");
        }
        if let Some(expected) = self
            .pending
            .as_ref()
            .and_then(|q| q.expected_session.as_ref())
            && self.read.session.as_ref() != Some(expected)
        {
            return Some("The assistant session changed. Delivery is uncertain.");
        }
        if self.pending.is_none()
            && self
                .input
                .read(cx)
                .value()
                .chars()
                .nth(MAX_QUESTION_CHARS)
                .is_some()
        {
            return Some("Question too long.");
        }
        None
    }
}

impl Shell {
    // Leaving a lost turn is local, even when the assistant is no longer
    // available. Never turn the frozen words into a new sendable draft.
    pub(super) fn ask_discard(
        &mut self,
        visit: u64,
        key: &armageddon_proto::OpaqueId,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(p) = self.ask.as_mut().filter(|p| {
            p.open
                && p.visit == visit
                && !p.sending
                && p.evidence.is_none()
                && p.pending.as_ref().is_some_and(|q| &q.key == key)
        }) else {
            return;
        };
        p.pending = None;
        p.error = None;
        p.input.update(cx, |i, cx| {
            i.set_value("", w, cx);
            i.set_disabled(false, cx);
        });
        p.input.focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub(super) fn ask_send(&mut self, retry: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_ask(w, cx) || self.local_submission(retry, w, cx) {
            return;
        }
        self.submit_turn(
            if retry {
                Submit::Retry
            } else {
                Submit::Question
            },
            w,
            cx,
        );
    }

    pub(super) fn submit_turn(&mut self, submit: Submit, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(p) = self.ask.as_ref().filter(|p| {
            p.open && p.blocked(cx).is_none() && !p.working(cx) && p.evidence.is_none()
        }) else {
            return;
        };
        let retry = matches!(submit, Submit::Retry);
        let request = match (&p.pending, submit) {
            (Some(request), Submit::Retry) => request.clone(),
            (None, kind @ (Submit::Question | Submit::Walkthrough)) => {
                if p.chip.is_some() && p.chip != self.ask_context(cx) {
                    return;
                }
                let mut bytes = [0; 16];
                if getrandom::fill(&mut bytes).is_err() {
                    if let Some(p) = &mut self.ask {
                        p.error = Some("Couldn’t prepare the question.");
                        cx.notify()
                    }
                    return;
                }
                let Ok(key) = format!("{:032x}", u128::from_be_bytes(bytes)).try_into() else {
                    return;
                };
                let selection = p
                    .chip
                    .as_ref()
                    .map_or(AskSelection::None, |c| c.selection.clone());
                let turn = if matches!(kind, Submit::Walkthrough) {
                    let AskSelection::Proposal { id, revision } = selection else {
                        return;
                    };
                    AskTurn::Walkthrough {
                        proposal: id,
                        revision,
                    }
                } else {
                    AskTurn::Question {
                        text: p.input.read(cx).value().to_string(),
                        selection,
                    }
                };
                Ask {
                    key,
                    expected_session: p.read.session.clone(),
                    turn,
                }
            }
            _ => return,
        };
        if request.check().is_err() {
            return;
        }
        let Some(panel) = &mut self.ask else { return };
        let connection = panel.read.connection;
        let visit = panel.visit;
        if panel.focus.contains_focused(w, cx) {
            panel.focus.focus(w, cx);
        }
        panel.walk = None;
        panel.route += 1;
        panel.sending = true;
        panel.pending = Some(request.clone());
        panel.error = None;
        panel.input.update(cx, |i, cx| i.set_disabled(true, cx));
        let reply = store.update(cx, |s, _| s.call(&request));
        cx.spawn_in(w, async move |shell, cx| {
            let result = reply.await;
            let _ = shell.update_in(cx, |s, w, cx| {
                let Some(p) = s
                    .ask
                    .as_mut()
                    .filter(|p| p.pending.as_ref() == Some(&request))
                else {
                    return;
                };
                p.sending = false;
                match result {
                    Ok(r) if matches_turn(&r, &request) => {
                        p.pending = None;
                        p.input.update(cx, |i, cx| {
                            i.set_disabled(false, cx);
                            i.set_value("", w, cx);
                        });
                        if p.open && p.read.session.as_ref() != Some(&r.session) {
                            // An initial receipt can supply the first ID. After
                            // a reconnect, rely on the new socket's own lookup.
                            if p.read.connection == connection
                                && p.read.discovered
                                && p.read.session.is_none()
                            {
                                p.read.session = Some(r.session.clone());
                                store.update(cx, |s, cx| s.watch(Topic::Agent(r.session), cx));
                            } else {
                                p.release(cx);
                                s.sync_ask(cx);
                            }
                        }
                    }
                    Err(e) => {
                        let unknown =
                            matches!(&e,CallError::Api(a) if a.code==ApiErrorCode::UnknownMethod);
                        if unknown {
                            p.unsupported = connection;
                        }
                        if !retry && (unknown || refused(&e)) {
                            p.pending = None;
                            p.input.update(cx, |i, cx| i.set_disabled(false, cx));
                            p.error = Some(refusal(&e, false));
                        } else if retry && refused(&e) {
                            p.error = Some(refusal(&e, true));
                        }
                    }
                    // Malformed success, timeouts and lost replies all keep
                    // the original request frozen. Only Retry can resend it.
                    Ok(_) => {}
                }
                // Restore typing only if this visit still owns the keyboard.
                if let Some(p) = &s.ask
                    && p.open
                    && p.visit == visit
                    && p.pending.is_none()
                    && p.evidence.is_none()
                    && w.is_window_active()
                    && p.focus.is_focused(w)
                {
                    p.input.focus_handle(cx).focus(w, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ask_stop(
        &mut self,
        stamp: session::Stamp,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_ask(w, cx) {
            return;
        }
        let Some(store) = Store::global(cx).filter(|s| s.read(cx).can(Capability::Operate)) else {
            return;
        };
        let Some(p) = self
            .ask
            .as_mut()
            .filter(|p| p.matches(stamp, cx) && !p.stopped && p.working(cx))
        else {
            return;
        };
        let Some(session) = p.read.session.clone() else {
            return;
        };
        p.stopped = true;
        let reply = store.update(cx, |s, _| {
            s.call(&StopAgent {
                session: session.clone(),
            })
        });
        cx.spawn(async move |shell, cx| {
            let result = reply.await;
            let _ = shell.update(cx, |s, cx| {
                if let Some(p) = s
                    .ask
                    .as_mut()
                    .filter(|p| p.visit == stamp.visit && p.stopped)
                    && !result.is_ok_and(|r| {
                        r.id == session
                            && r.role == AgentRole::Assistant
                            && matches!(r.state, SessionState::Stopped)
                    })
                {
                    p.error = Some("Couldn’t confirm Stop. Reopen Ask to check.");
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }
}

fn matches_turn(receipt: &AskReceipt, request: &Ask) -> bool {
    request
        .expected_session
        .as_ref()
        .is_none_or(|id| id == &receipt.session)
        && matches!(&receipt.entry.what, EntryWhat::You{text:you} if you == match &request.turn {
            AskTurn::Question{text,..} => text.as_str(),
            AskTurn::Walkthrough{..} => WALK_TEXT,
        })
}

fn refusal(e: &CallError, retry: bool) -> &'static str {
    match (e, retry) {
        (CallError::Api(a), true) if a.code == ApiErrorCode::Unavailable => {
            "Ask is unavailable right now. Delivery is still uncertain."
        }
        (CallError::Api(a), false) if a.code == ApiErrorCode::Unavailable => {
            "Ask is unavailable right now."
        }
        (_, true) => "Retry refused. Original delivery is still uncertain.",
        (_, false) => crate::api::words::call_error(e),
    }
}

pub(super) fn refused(e: &CallError) -> bool {
    match e {
        CallError::Busy | CallError::Offline | CallError::NotAllowed | CallError::TooLarge => true,
        CallError::Api(a) => matches!(
            a.code,
            ApiErrorCode::InvalidParams
                | ApiErrorCode::Forbidden
                | ApiErrorCode::NotFound
                | ApiErrorCode::Conflict
                | ApiErrorCode::Unavailable
        ),
        _ => false,
    }
}
