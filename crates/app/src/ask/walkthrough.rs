//! Only a deliberate Inbox action starts a walkthrough. The transcript
//! supplies both the stored words and the typed ranges within them.
use super::*;
use crate::inbox::{card::Investigation, list::Walkthrough};
use armageddon_proto::local_api::ProposalId;

impl Shell {
    pub(super) fn watch_walkthrough(&self, w: &mut Window, cx: &mut Context<Self>) {
        cx.subscribe_in(&self.inbox, w, |s, _, request: &Walkthrough, w, cx| {
            if !s.can_ask(w, cx)
                || !keys::new_workstream_allowed(w)
                || s.place != Place::Inbox
                || s.inbox.read(cx).walkthrough_target(cx) != Some(request.0)
            {
                return;
            }
            let Some(chip) = s.ask_context(cx) else {
                return;
            };
            if !s.ask_open() {
                s.open_ask(w, cx);
            }
            let Some(p) = &mut s.ask else { return };
            if p.walk.is_some() || !p.free(cx) {
                return;
            }
            p.route += 1;
            p.chip = Some(chip);
            p.read.origin = Some(request.0);
            p.walk = Some(request.0);
            p.input.focus_handle(cx).focus(w, cx);
            s.continue_walk(w, cx);
            cx.notify();
        })
        .detach();
        // Opening Ask can require both assistant discovery and a first
        // snapshot. Observe those changes, never dispatch from rendering.
        cx.observe_in(&cx.entity(), w, |s, _, w, cx| {
            s.continue_walk(w, cx);
            let Some(p) = s.ask.as_mut().filter(|p| p.open) else {
                return;
            };
            let follow = p
                .read
                .current(cx)
                .and_then(|page| page.entries.last())
                .is_some_and(|entry| p.steps(entry.n).is_some());
            if p.follow_up != follow {
                p.follow_up = follow;
                p.input.update(cx, |i, cx| {
                    i.set_placeholder(
                        if follow {
                            "Ask a follow-up"
                        } else {
                            "Ask anything"
                        },
                        w,
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    fn continue_walk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.ask.as_ref().filter(|p| p.walk.is_some()) else {
            return;
        };
        let current = p.open
            && p.free(cx)
            && self.place == Place::Inbox
            && self.can_ask(w, cx)
            && p.chip.is_some()
            && p.chip == self.ask_context(cx)
            && p.walk == self.inbox.read(cx).walkthrough_target(cx)
            && p.read.connection.is_some()
            && p.read.error.is_none();
        if current
            && (!p.read.discovered || p.read.session.is_some() && p.read.current(cx).is_none())
        {
            return;
        }
        let Some(p) = &mut self.ask else { return };
        p.walk = None;
        if current {
            self.submit_turn(compose::Submit::Walkthrough, w, cx);
        }
    }

    pub(in crate::shell) fn may_open_investigation(&self, w: &mut Window, cx: &mut App) -> bool {
        !self.ask_open()
            || self.can_ask(w, cx)
                && self
                    .ask
                    .as_ref()
                    .is_some_and(|p| p.free(cx) && p.walk.is_none())
    }

    fn walk_source(&self, n: u64, cx: &App) -> Option<Investigation> {
        let p = self.ask.as_ref()?;
        let (id, revision, _) = p.steps(n)?;
        if !p.free(cx) || p.walk.is_some() || p.working(cx) || p.blocked(cx).is_some() {
            return None;
        }
        let AskSelection::Proposal {
            id: current,
            revision: rev,
        } = self.ask_context(cx)?.selection
        else {
            return None;
        };
        if &current != id || revision != rev {
            return None;
        }
        let inbox = self.inbox.read(cx);
        let target = inbox.investigation_target(cx)?;
        (p.read.origin == Some(target) && inbox.walkthrough_target(cx) == Some(target))
            .then_some(target)
    }

    pub(super) fn story(&self, n: u64, answer: &str, cx: &Context<Self>) -> Option<AnyElement> {
        let p = self.ask.as_ref()?;
        let (_, _, steps) = p.steps(n)?;
        let stamp = p.stamp();
        let open = p.read.expanded.get(&n).copied().unwrap_or(Some(0));
        let t = cx.theme();
        let mut card = v_flex()
            .w_full()
            .bg(t.background)
            .rounded(px(12.))
            .overflow_hidden();
        for (i, step) in steps.iter().enumerate() {
            let selected = open == Some(i);
            let title = match step.kind {
                StepKind::MrChanges => "What the MR changes",
                StepKind::BeforeAndAfter => "Before and after",
                StepKind::Problem => "Where the problem is",
                StepKind::Discovery => "How it was found",
                StepKind::WhyPost => "Why it’s worth posting",
                StepKind::Summary => "Summary",
                StepKind::Evidence => "Evidence",
                StepKind::Reason => "Reason",
            };
            let header = h_flex()
                .id(SharedString::from(format!("walk-step-{n}-{i}")))
                .debug_selector(move || format!("walk-step-{n}-{i}"))
                .w_full()
                .h(px(40.))
                .px(px(12.))
                .gap(px(10.))
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .focus_ring(cx)
                .hover(|d| d.bg(t.accent))
                .child(
                    h_flex()
                        .size(px(20.))
                        .rounded_full()
                        .justify_center()
                        .bg(if selected { t.primary } else { t.secondary })
                        .child(text(
                            11.,
                            600,
                            if selected {
                                t.primary_foreground
                            } else {
                                t.muted_foreground
                            },
                            (i + 1).to_string(),
                        )),
                )
                .child(text(13., 500, t.foreground, title).flex_1())
                .child(icon(
                    if selected {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    14,
                    t.muted_foreground,
                ))
                .on_click(cx.listener(move |s, e: &gpui::ClickEvent, _, cx| {
                    if e.click_count() <= 1
                        && let Some(p) = s.ask.as_mut()
                        && p.matches(stamp, cx)
                        && p.steps(n).is_some()
                    {
                        p.read.expanded.insert(n, (!selected).then_some(i));
                        p.list.remeasure();
                        cx.notify();
                    }
                }));
            if i > 0 {
                card = card.child(
                    div()
                        .h(px(1.))
                        .ml(px(42.))
                        .bg(States::current(cx).border_subtle.0),
                );
            }
            card = card.child(header);
            if selected {
                card = card.child(
                    text(13., 400, t.muted_foreground, step_words(answer, step))
                        .debug_selector(move || format!("walk-body-{n}-{i}"))
                        .pl(px(42.))
                        .pr(px(12.))
                        .pb(px(12.)),
                );
            }
        }
        let mut story = v_flex().w_full().gap(px(16.)).items_start().child(card);
        if let Some(source) = self.walk_source(n, cx) {
            story = story.child(
                h_flex()
                    .id(SharedString::from(format!("walk-investigate-{n}")))
                    .debug_selector(move || format!("walk-investigate-{n}"))
                    .h(px(28.))
                    .rounded(px(8.))
                    .px(px(12.))
                    .gap(px(6.))
                    .bg(t.secondary)
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .focus_ring(cx)
                    .hover(|d| d.bg(t.secondary_hover))
                    .child(icon("search", 14, t.foreground))
                    .child(text(13., 500, t.foreground, "Investigate further"))
                    .on_click(cx.listener(move |s, e: &gpui::ClickEvent, w, cx| {
                        if e.click_count() <= 1
                            && s.can_ask(w, cx)
                            && s.ask.as_ref().is_some_and(|p| p.matches(stamp, cx))
                            && s.walk_source(n, cx) == Some(source)
                        {
                            s.inbox.update(cx, |i, cx| i.investigate(source, cx));
                        }
                    })),
            );
        }
        Some(story.into_any_element())
    }
}

impl Panel {
    fn free(&self, cx: &App) -> bool {
        !self.local.blocks_turn()
            && self.pending.is_none()
            && !self.sending
            && self.evidence.is_none()
            && self.input.read(cx).value().is_empty()
    }

    // A question can be on an older page. Until both typed details match
    // stored entries, show plain Words without inferring a source.
    pub(super) fn steps(&self, n: u64) -> Option<(&ProposalId, u32, &[WalkthroughStep])> {
        let (
            _,
            AskDetail::Answer {
                question_n, steps, ..
            },
        ) = self.read.details.get(&n)?
        else {
            return None;
        };
        let (
            _,
            AskDetail::Walkthrough {
                proposal, revision, ..
            },
        ) = self.read.details.get(question_n)?
        else {
            return None;
        };
        let duplicate = self.read.details.values().any(|(_,d)| {
            matches!(d, AskDetail::Answer{n:other,question_n:q,..} if *other!=n && q==question_n)
        });
        if steps.is_empty() || duplicate {
            return None;
        }
        Some((proposal, *revision, steps))
    }
}

pub(super) fn step_words(answer: &str, step: &WalkthroughStep) -> String {
    visible(
        &answer
            .chars()
            .skip(step.start)
            .take(step.end - step.start)
            .collect::<String>(),
    )
}
