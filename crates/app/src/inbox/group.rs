//! A workstream heading opens a read-only review. Only its last button
//! can confirm that same review, after checking it all over again.
use super::*;
use crate::ui::StyledExt as _;
use armageddon_proto::local_api::{
    ApiErrorCode, WorkstreamId,
    autonomy::GetAutonomy,
    bridges::GetBridge,
    proposals::{GroupApproved, StateName},
};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use gpui::AsyncApp;
use std::rc::Rc;

#[path = "group_review.rs"]
mod review;

/// Why `workstream` has no group to review, as the review reads it from the store.
#[cfg(test)]
pub(super) fn refusal(store: &Store, workstream: &WorkstreamId) -> Option<String> {
    review::Members::read(store, workstream).err()
}

#[cfg(test)]
pub(super) use review::PUSH_ALONE;
use review::{CHANGED, Members, Registration, Review};

#[derive(Default)]
pub(super) struct Groups {
    visit: u64,
    held: bool,
    pane: Option<Pane>,
    // A write outlives the pane, including across route changes.
    sending: Option<Rc<Members>>,
    pub(super) deciding: std::collections::HashSet<ProposalId>,
}

struct Pane {
    members: Rc<Members>,
    review: Option<Review>,
    busy: bool,
    read: Option<Task<()>>,
    error: Option<Failure>,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

enum Failure {
    Changed,
    Message(String),
}

// Revealing held rows doesn't make the whole group eligible. Use live
// membership so the hint goes away when Focus ends.
fn held_by_focus(id: &WorkstreamId, cx: &App) -> bool {
    let Some(store) = Store::global(cx) else {
        return false;
    };
    let s = store.read(cx);
    let Some(inbox) = s.inbox() else { return false };
    s.has_inbox_snapshot()
        && inbox.summary.focus.is_some()
        && inbox
            .rows
            .iter()
            .any(|r| r.workstream.as_ref().is_some_and(|w| &w.id == id) && !through(r))
}

impl Groups {
    #[cfg(test)]
    pub(super) fn first(&self) -> (&str, &str, &serde_json::Value) {
        let item = &self
            .pane
            .as_ref()
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .evidence[0];
        (&item.heading, &item.identity, &item.payload)
    }
    pub(super) fn error(&self, cx: &App) -> Option<&str> {
        let pane = self.pane.as_ref()?;
        match pane.error.as_ref()? {
            Failure::Message(message) => Some(message),
            Failure::Changed if held_by_focus(&pane.members.workstream, cx) => {
                Some("Focus is holding decisions in this group. Review the group when Focus ends.")
            }
            Failure::Changed => Some(CHANGED),
        }
    }
    #[cfg(test)]
    pub(super) fn ready(&self) -> bool {
        self.pane
            .as_ref()
            .is_some_and(|p| !p.busy && p.review.is_some())
    }
    pub(super) fn sending(&self) -> bool {
        self.sending.is_some()
    }
    pub(super) fn open(&self) -> bool {
        self.pane.is_some()
    }
    pub(super) fn leave(&mut self) {
        self.held = false;
        self.visit += 1;
        self.pane = None;
    }
    pub(super) fn pending(&self, id: &ProposalId) -> bool {
        self.sending
            .as_ref()
            .is_some_and(|m| m.rows.iter().any(|r| &r.id == id))
    }
    pub(super) fn selected(&self, id: &RowId) -> bool {
        self.pane.as_ref().is_some_and(|p| {
            p.members
                .rows
                .iter()
                .any(|r| matches!(id, RowId::Proposal(i) if *i == r.id))
        })
    }
    fn fail(&mut self, message: Failure) {
        if let Some(p) = &mut self.pane {
            p.read = None;
            p.error = Some(message);
            p.review = None;
            p.busy = false;
        }
    }
}

fn read_error(error: CallError) -> String {
    crate::api::words::call_error(&error).into()
}

pub(crate) fn conflict_state(state: StateName) -> &'static str {
    match state {
        StateName::Pending => "Pending",
        StateName::CountingDown => "Counting down",
        StateName::Sending => "Sending",
        StateName::Sent => "Sent",
        StateName::Failed => "Failed",
        StateName::NotSent => "Not sent",
        StateName::Unknown => "Outcome unknown",
        StateName::Expired => "Expired",
        StateName::Stale => "Stale",
        StateName::Deferred => "Deferred",
        StateName::Hidden => "Hidden",
        StateName::Rejected => "Rejected",
        StateName::Dismissed => "Dismissed",
        StateName::Accepted => "Accepted",
        StateName::Withdrawn => "Withdrawn",
    }
}

const UNCERTAIN: &str = "Couldn't confirm the result. Check Activity before approving again.";

fn write_error(error: CallError) -> String {
    match &error {
        // An unreadable success reply also arrives as Internal.
        CallError::Timeout | CallError::Disconnected => return UNCERTAIN.into(),
        CallError::Api(e) => match e.code {
            ApiErrorCode::Internal | ApiErrorCode::Other(_) => return UNCERTAIN.into(),
            ApiErrorCode::Conflict => {
                let mut text = String::from("Nothing was approved. Review the changed decisions.");
                for conflict in &e.details.conflicts {
                    text.push_str(&format!(
                        "\n{} · {}",
                        conflict.id,
                        conflict_state(conflict.state)
                    ));
                }
                return text;
            }
            ApiErrorCode::Forbidden => {
                return "Nothing was approved. You don't have permission to approve these decisions.".into();
            }
            _ => {}
        },
        _ => {}
    }
    format!(
        "Nothing was approved. {}.",
        crate::api::words::call_error(&error)
    )
}

// Each future issues its request only when polled. A large group can't
// occupy the entire client queue or schedule unbounded reads.
async fn details<T>(
    store: &Entity<Store>,
    m: &Members,
    cx: &AsyncApp,
    take: impl Fn(&ProposalBrief, Proposal) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let take = &take;
    stream::iter(&m.rows)
        .map(|r| async move {
            let p = store
                .update(&mut cx.clone(), |s, _| s.get_proposal(&r.id))
                .await
                .map_err(read_error)?;
            if p.brief.id != r.id {
                return Err(CHANGED.into());
            }
            take(r, p)
        })
        .buffered(4)
        .try_collect()
        .await
}

async fn read(store: &Entity<Store>, m: &Members, cx: &mut AsyncApp) -> Result<Review, String> {
    let auth = store
        .update(cx, |s, _| s.call(&GetAutonomy {}))
        .await
        .map_err(read_error)?;
    if auth.revision.is_none() {
        return Err(CHANGED.into());
    }
    let app = &*cx;
    stream::iter(&m.bridges)
        .map(|b| async move {
            let got = store
                .update(&mut app.clone(), |s, _| {
                    s.call(&GetBridge { id: b.id.clone() })
                })
                .await
                .map_err(read_error)?;
            if &Registration::read(&got)? != b {
                return Err(CHANGED.to_owned());
            }
            Ok(())
        })
        .buffered(4)
        .try_collect::<Vec<_>>()
        .await?;
    let verified = details(store, m, cx, |r, p| Review::item(m, &auth, r, p)).await?;
    let end = store
        .update(cx, |s, _| s.call(&GetAutonomy {}))
        .await
        .map_err(read_error)?;
    if end.revision != auth.revision {
        return Err(CHANGED.into());
    }
    Review::new(m, auth, verified)
}

impl InboxView {
    #[cfg(test)]
    pub(crate) fn notice_review(
        &self,
    ) -> Option<(
        u64,
        armageddon_proto::local_api::proposals::ApproveWorkstream,
    )> {
        let pane = self.groups.pane.as_ref()?;
        let review = pane.review.as_ref()?;
        (!pane.busy).then(|| (self.groups.visit, review.request.clone()))
    }

    fn members(&self, id: &WorkstreamId, cx: &App) -> Option<Members> {
        if !self.shown
            || self.triage
            || self.filters.active()
            || self.writing_answer(cx)
            || self.groups.sending.is_some()
            || self
                .card
                .as_ref()
                .is_some_and(|(_, c)| c.read(cx).editing() || c.read(cx).busy())
        {
            return None;
        }
        let store = Store::global(cx)?;
        let m = Members::read(store.read(cx), id).ok()?;
        if m.rows.iter().any(|r| {
            self.groups.deciding.contains(&r.id)
                || self
                    .saving
                    .get(&r.id)
                    .is_some_and(|(_, task)| task.peek() != Some(&true))
        }) {
            return None;
        }
        Some(m)
    }

    pub(super) fn follow_group(&mut self, cx: &App) {
        if let Some(p) = &self.groups.pane
            && p.error.is_none()
            && self.groups.sending.is_none()
            && self.members(&p.members.workstream, cx).as_ref() != Some(p.members.as_ref())
        {
            self.groups.fail(Failure::Changed);
        }
    }

    fn begin_group(&mut self, m: Rc<Members>, w: &mut Window, cx: &mut Context<Self>) {
        if self.filters.menu || self.members(&m.workstream, cx).as_ref() != Some(m.as_ref()) {
            return;
        }
        self.groups.leave();
        let focus = cx.focus_handle();
        focus.focus(w, cx);
        self.groups.pane = Some(Pane {
            members: m,
            review: None,
            busy: false,
            read: None,
            error: None,
            scroll: ScrollHandle::new(),
            focus,
        });
        self.check_group(self.groups.visit, cx);
    }

    fn check_group(&mut self, visit: u64, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(p) = &self.groups.pane else {
            return;
        };
        if visit != self.groups.visit || p.busy || p.error.is_some() || self.filters.menu {
            return;
        }
        let m = p.members.clone();
        if self.members(&m.workstream, cx).as_ref() != Some(m.as_ref()) {
            self.groups.fail(Failure::Changed);
            cx.notify();
            return;
        }
        if let Some(p) = &mut self.groups.pane {
            p.busy = true;
        }
        cx.notify();
        // Dropping a visit cancels its reads. Once sent, a write always
        // finishes independently, even if another page is now open.
        let task = cx.spawn(async move |this, cx| {
            let got = read(&store, &m, cx).await;
            this.update(cx, |v, cx| {
                if v.groups.visit != visit {
                    return;
                }
                v.follow_group(cx);
                let Some(p) = v.groups.pane.as_mut() else {
                    return;
                };
                if p.error.is_some() {
                    return;
                }
                cx.notify();
                let fresh = match got {
                    Ok(r) => r,
                    Err(e) => {
                        v.groups.fail(Failure::Message(e));
                        return;
                    }
                };
                let Some(displayed) = &p.review else {
                    p.review = Some(fresh);
                    p.busy = false;
                    return;
                };
                if &fresh != displayed || v.filters.menu {
                    v.groups.fail(Failure::Changed);
                    return;
                }
                let Some(mark) = store.read(cx).inbox().map(InboxState::mark) else {
                    return;
                };
                v.send_group(store, m, visit, fresh, mark, cx);
            })
            .ok();
        });
        if let Some(p) = &mut self.groups.pane {
            p.read = Some(task);
        }
    }

    fn send_group(
        &mut self,
        store: Entity<Store>,
        m: Rc<Members>,
        visit: u64,
        fresh: Review,
        mark: u64,
        cx: &mut Context<Self>,
    ) {
        self.groups.sending = Some(m.clone());
        let call = store.update(cx, |s, _| s.call(&fresh.request));
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let success = match result {
                Ok(GroupApproved { rows }) if review::complete(&m, &rows) => {
                    apply(&store, &m, rows, mark, cx);
                    true
                }
                other => {
                    let issue = match other {
                        Err(error) => write_error(error),
                        Ok(_) => UNCERTAIN.into(),
                    };
                    this.update(cx, |v, cx| {
                        if v.groups.visit == visit {
                            v.groups.fail(Failure::Message(issue.clone()));
                            cx.notify();
                        }
                    })
                    .ok();
                    if store.read_with(cx, |s, _| s.client().connection() == Some(m.socket))
                        && let Ok(rows) = details(&store, &m, cx, |_, p| Ok(p.brief)).await
                    {
                        apply(&store, &m, rows, mark, cx);
                    }
                    false
                }
            };
            this.update(cx, |v, cx| {
                v.groups.sending = None;
                if v.groups.visit == visit && success {
                    v.groups.leave();
                    v.focus_list = true;
                    v.follow(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn heading(
        &self,
        title: &str,
        ws: Option<(&WorkstreamId, usize)>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let selected = ws.is_some_and(|(id, _)| {
            self.groups
                .pane
                .as_ref()
                .is_some_and(|p| &p.members.workstream == id)
        });
        let mut head = h_flex()
            .when(selected, |h| {
                h.bg(States::current(cx).selected_row.0).rounded(px(6.))
            })
            .flex_none()
            .px(px(12.))
            .gap(px(8.))
            .mt(px(8.))
            .py(px(6.))
            .child(
                cut(
                    12.,
                    500,
                    if selected {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                    title.to_owned(),
                )
                .flex_1()
                .min_w_0()
                .line_height(px(16.)),
            );
        let Some((id, n)) = ws else {
            return head.into_any_element();
        };
        head = head.child(text(12., 400, theme.muted_foreground, n.to_string()));
        let Some(m) = self.members(id, cx) else {
            return head.into_any_element();
        };
        let m = Rc::new(m);
        let label = format!("review-{id}");
        let visit = self.groups.visit;
        head.id(SharedString::from(label.clone()))
            .debug_selector(move || label)
            .key_context("GroupHeading")
            .focusable()
            .tab_stop(true)
            .focus_ring(cx)
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(theme.list_hover))
            .on_click(cx.listener(move |v, _, w, cx| {
                if v.groups.visit == visit {
                    v.begin_group(m.clone(), w, cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn group_pane(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let p = self.groups.pane.as_ref()?;
        let theme = cx.theme().clone();
        let title = &p.members.rows.first()?.workstream.as_ref()?.title;
        let n = p.members.rows.len();
        let visit = self.groups.visit;
        let mut content = v_flex()
            .w_full()
            .max_w(px(680.))
            .gap(px(12.))
            .child(text(
                22.,
                600,
                theme.foreground,
                agent_words::visible(title),
            ))
            .child(text(
                13.,
                400,
                theme.muted_foreground,
                format!("{n} decisions"),
            ));
        if let Some(error) = self.groups.error(cx) {
            content = content.child(
                div()
                    .w_full()
                    .child(crate::inbox::look::rich(
                        &crate::inbox::markdown::plain(error),
                        13.,
                        States::current(cx).failed.foreground.0,
                        cx,
                    ))
                    .debug_selector(|| "review-error".into()),
            );
        } else if let Some(review) = &p.review {
            for e in &review.evidence {
                content = content.child(e.panel(cx));
            }
            let action = if p.busy {
                text(
                    13.,
                    500,
                    theme.muted_foreground,
                    if self.groups.sending.is_some() {
                        "Approving…"
                    } else {
                        "Checking…"
                    },
                )
                .into_any_element()
            } else {
                ui::button(
                    SharedString::from(format!("approve-{visit}")),
                    format!("Approve all {n}"),
                    ButtonKind::Primary,
                    ButtonHeight::Main,
                    ButtonState::Ready,
                    cx,
                )
                .debug_selector(|| "approve-all".into())
                .on_click(cx.listener(move |v, _, w, cx| {
                    if v.groups.visit == visit
                        && let Some(p) = &v.groups.pane
                    {
                        p.focus.focus(w, cx);
                        v.check_group(visit, cx);
                    }
                }))
                .into_any_element()
            };
            // At narrow widths the reply heading may have scrolled away.
            let broadcasts = review
                .evidence
                .iter()
                .filter(|e| e.payload["broadcast"] == true)
                .count();
            let mut footer = h_flex().gap(px(12.)).justify_end();
            if broadcasts > 0 {
                let message = if broadcasts == 1 {
                    "1 reply also posts to the channel".to_owned()
                } else {
                    format!("{broadcasts} replies also post to their channels")
                };
                footer = footer.child(
                    text(13., 500, theme.foreground, message)
                        .debug_selector(|| "channel-audience".into()),
                );
            }
            content = content.child(footer.child(action));
        } else {
            content = content.child(text(13., 400, theme.muted_foreground, "Checking…"));
        }
        let scroll = p.scroll.clone();
        Some(
            div()
                .id(SharedString::from(format!("review-{visit}")))
                .track_focus(&p.focus)
                .key_context("GroupReview")
                .absolute()
                .top(px(BAR_HEIGHT))
                .left_0()
                .right_0()
                .bottom_0()
                .overflow_y_scroll()
                .track_scroll(&p.scroll)
                .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, _, _| {
                    v.groups.held = e.is_held || e.prefer_character_input;
                }))
                .capture_key_up(cx.listener(|v, _: &gpui::KeyUpEvent, w, _| {
                    if v.groups.held {
                        w.prevent_default();
                    }
                }))
                .on_action(cx.listener(|v, _: &keys::FocusNext, w, cx| {
                    if let Some(p) = &v.groups.pane
                        && p.focus.is_focused(w)
                    {
                        p.scroll.scroll_to_bottom();
                    }
                    cx.propagate();
                }))
                .on_key_down(move |e, w, cx| {
                    let mut at = scroll.offset();
                    let page = scroll.bounds().size.height - px(28.);
                    match e.keystroke.key.as_str() {
                        "pagedown" => at.y -= page,
                        "pageup" => at.y += page,
                        "home" => at.y = px(0.),
                        "end" => at.y = -scroll.max_offset().y,
                        _ => return,
                    }
                    scroll.set_offset(at);
                    w.refresh();
                    cx.stop_propagation();
                })
                .child(h_flex().w_full().justify_center().p(px(28.)).child(content))
                .into_any_element(),
        )
    }
}

fn apply(
    store: &Entity<Store>,
    m: &Members,
    rows: Vec<ProposalBrief>,
    mark: u64,
    cx: &mut AsyncApp,
) {
    store.update(cx, |s, cx| {
        if s.client().connection() == Some(m.socket) && s.has_inbox_snapshot() {
            for row in rows {
                s.answer_row(row, mark, cx);
            }
        }
    });
}

impl review::Evidence {
    fn panel(&self, cx: &App) -> gpui::Div {
        use crate::inbox::{look, markdown};
        let t = cx.theme();
        let body = |s: &str, size, color| {
            look::rich(&markdown::plain(&agent_words::visible(s)), size, color, cx)
        };
        let mut panel = preview_box(true, cx)
            .gap(px(6.))
            .flex_none()
            .child(body(&self.heading, 15., t.foreground))
            .child(body(&self.identity, 12., t.muted_foreground));
        // The outgoing message is the only field given special treatment.
        // Everything else, including explicit nulls, stays visible verbatim.
        let message = self.text_key.and_then(|key| self.payload[key].as_str());
        if let Some(fields) = self.payload.as_object() {
            let targets = fields
                .iter()
                .filter(|(k, _)| message.is_none() || Some(k.as_str()) != self.text_key)
                .map(|(k, v)| format!("{}  {v}", k.replace('_', " ")))
                .collect::<Vec<_>>()
                .join("  ·  ");
            if !targets.is_empty() {
                panel = panel.child(body(&targets, 13., t.foreground));
            }
        }
        if !self.conditions.is_empty() {
            let checks = self
                .conditions
                .as_map()
                .iter()
                .map(|(k, v)| format!("{} = {v}", k.replace('_', " ")))
                .collect::<Vec<_>>()
                .join(" · ");
            panel = panel.child(body(
                &format!("Requires  {checks}"),
                12.,
                t.muted_foreground,
            ));
        }
        if let Some(code) = &self.inline {
            panel = panel.child(code.draw(false, false, cx));
        }
        if let Some(msg) = message {
            let (seed, name) = &self.author;
            panel = panel.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(12.))
                    .mt(px(6.))
                    .child(ui::message_avatar(seed, name, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(body(name, 13., t.foreground))
                            .child(body(msg, 15., t.foreground)),
                    ),
            );
        }
        panel
    }
}
