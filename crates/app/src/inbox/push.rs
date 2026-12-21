//! `git.push`'s preview: exactly what leaves the machine (DESIGN §Behaviour). Where it goes, the
//! commit's author, committer and message, and every changed line, never cut: the daemon refuses
//! a push over its bounds, so the card never says "and N more". A push the card can't show whole
//! can't be approved.

use armageddon_proto::local_action::{GitPush, Signature};
use armageddon_proto::local_api::proposals::{
    FileMode, LineEnding, Proposal, ProposalState, PushDiff, PushFile, PushLine, What,
    check_preview_fields,
};
use armageddon_proto::requests::FileStatus;
use armageddon_proto::vocab::LocalActionKind;
use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, App, IntoElement, ParentElement as _, Styled as _, div, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::agents::words::visible;
use crate::inbox::look;
use crate::theme::States;
use crate::ui::{self, StyledExt as _, text};

/// Shown in place of a push the card can't show whole, which has no Approve.
pub const UNSHOWN: &str =
    "This push can't be shown in full. Dismiss it, or ask the Coder to prepare it again.";

pub fn is_push(p: &Proposal) -> bool {
    matches!(&p.brief.what, What::Action(a) if a.kind.local() == Some(LocalActionKind::GitPush))
}

/// The payload as the daemon pushes it, when it has only its own fields and passes its checks.
pub fn payload(p: &Proposal) -> Option<GitPush> {
    let What::Action(a) = &p.brief.what else {
        return None;
    };
    let d = p.action.as_ref()?;
    check_preview_fields(&a.kind, &d.payload).ok()?;
    let push: GitPush = serde_json::from_value(d.payload.clone()).ok()?;
    push.check().ok()?;
    Some(push)
}

/// The whole commit against its base, when it passes its checks.
pub fn diff(p: &Proposal) -> Option<&PushDiff> {
    let d = p.action.as_ref()?.context.push.as_ref()?;
    d.check().ok()?;
    Some(d)
}

/// Whether the card shows the whole push, so that Approve may approve it.
pub fn whole(p: &Proposal) -> bool {
    payload(p).is_some() && diff(p).is_some()
}

/// The title: "Push a fix for pay/api!120", from the payload or the row's gist.
pub fn title(p: &Proposal) -> String {
    let What::Action(a) = &p.brief.what else {
        return "Push a fix".into();
    };
    let payload = p.action.as_ref().map_or(&a.gist, |d| &d.payload);
    payload["change"]
        .as_str()
        .and_then(|c| armageddon_proto::Ref::try_from(c).ok())
        .map_or_else(
            || "Push a fix".into(),
            |r| format!("Push a fix for {}", visible(r.key())),
        )
}

pub(crate) fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// What a file's head says beside its path, when it isn't a plain change of lines.
pub(super) fn file_words(f: &PushFile) -> Option<String> {
    let mut words = Vec::new();
    match f.status {
        FileStatus::Added => words.push(if f.new_mode == Some(FileMode::Executable) {
            "New executable file"
        } else {
            "New file"
        }),
        FileStatus::Deleted => words.push("Deleted"),
        _ => match (f.old_mode, f.new_mode) {
            (Some(FileMode::Regular), Some(FileMode::Executable)) => words.push("Now executable"),
            (Some(FileMode::Executable), Some(FileMode::Regular)) => {
                words.push("No longer executable")
            }
            _ => {}
        },
    }
    if f.binary {
        words.push("Binary file");
    }
    (!words.is_empty()).then(|| words.join(" · "))
}

/// "Committed by …", when the committer isn't the author.
pub(super) fn committer(push: &GitPush) -> Option<String> {
    (push.committer != push.author).then(|| format!("Committed by {}", who(&push.committer)))
}

fn who(s: &Signature) -> String {
    format!("{} <{}>", visible(&s.name), visible(&s.email))
}

/// The preview's body, inside the card's box.
pub fn draw(p: &Proposal, cx: &App) -> AnyElement {
    // Only a push waiting for you needs to say it can't be approved.
    let pending = matches!(p.brief.state, ProposalState::Pending);
    let Some(push) = payload(p) else {
        return if pending {
            unshown(cx)
        } else {
            div().into_any_element()
        };
    };
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let where_to = v_flex()
        .w_full()
        .gap(px(4.))
        .child(look::verbatim(push.remote.as_str(), muted, cx))
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px(16.))
                .child(div().flex_1().min_w_0().child(look::verbatim(
                    push.branch.as_str(),
                    theme.foreground,
                    cx,
                )))
                .child(
                    text(
                        12.,
                        400,
                        muted,
                        format!(
                            "{} from {}",
                            short(push.new.as_str()),
                            push.base
                                .as_ref()
                                .map_or_else(|| "new".to_owned(), |b| short(b.as_str()))
                        ),
                    )
                    .mono()
                    .flex_none(),
                ),
        );
    #[cfg(test)]
    let where_to = gpui::InteractiveElement::debug_selector(where_to, || "push-to".into());
    let mut col = v_flex()
        .w_full()
        .gap(px(20.))
        .child(where_to)
        .child(commit(&push, cx));
    match diff(p) {
        Some(d) => {
            col = col.children(d.files.iter().enumerate().map(|(i, f)| file(i, f, cx)));
            if !d.left_out.is_empty() {
                let left = v_flex()
                    .w_full()
                    .gap(px(4.))
                    .child(text(13., 600, theme.foreground, "Left out"))
                    .children(
                        d.left_out
                            .iter()
                            .map(|path| look::verbatim(path.as_str(), muted, cx)),
                    );
                #[cfg(test)]
                let left =
                    gpui::InteractiveElement::debug_selector(left, || "push-left-out".into());
                col = col.child(left);
            }
        }
        None if pending => col = col.child(unshown(cx)),
        None => {}
    }
    col.into_any_element()
}

fn unshown(cx: &App) -> AnyElement {
    let notice = div().w_full().child(look::rich(
        &crate::inbox::markdown::plain(UNSHOWN),
        14.,
        cx.theme().foreground,
        cx,
    ));
    #[cfg(test)]
    let notice = gpui::InteractiveElement::debug_selector(notice, || "push-unshown".into());
    notice.into_any_element()
}

/// The author as the change.comment card draws a person, the message as written under them.
fn commit(push: &GitPush, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let subtle = States::current(cx).foreground_subtle.0;
    let author = &push.author;
    let body = v_flex()
        .w_full()
        .gap(px(8.))
        .child(look::verbatim(&push.message, theme.foreground, cx))
        .when_some(committer(push), |s, line| {
            let line = text(13., 400, theme.muted_foreground, line).whitespace_normal();
            #[cfg(test)]
            let line = gpui::InteractiveElement::debug_selector(line, || "push-committer".into());
            s.child(line)
        });
    h_flex()
        .w_full()
        .items_start()
        .gap(px(12.))
        .child(ui::message_avatar(&author.email, &author.name, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            text(13., 600, theme.foreground, visible(&author.name))
                                .whitespace_normal()
                                .flex_none()
                                .max_w(gpui::relative(0.5)),
                        )
                        .child(div().flex_1().min_w_0().child(look::verbatim(
                            &author.email,
                            subtle,
                            cx,
                        ))),
                )
                .child(div().mt(px(2.)).w_full().child(body)),
        )
        .into_any_element()
}

/// A file's head, then its lines as the agent transcript draws a diff: number, − or +, text.
fn file(i: usize, f: &PushFile, cx: &App) -> AnyElement {
    #[cfg(not(test))]
    let _ = i;
    let theme = cx.theme();
    let states = States::current(cx);
    let muted = theme.muted_foreground;
    let head = h_flex()
        .w_full()
        .items_start()
        .gap(px(16.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(look::verbatim(f.path.as_str(), muted, cx)),
        )
        .when_some(file_words(f), |s, words| {
            s.child(text(12., 400, muted, words).flex_none())
        });
    let mut col = v_flex().w_full().gap(px(8.)).child(head);
    if !f.hunks.is_empty() {
        let mut body = v_flex()
            .w_full()
            .py(px(8.))
            .bg(states.code_background.0)
            .rounded(px(8.))
            .overflow_hidden();
        for (h, hunk) in f.hunks.iter().enumerate() {
            if h > 0 {
                body = body.child(text(12., 400, muted, "…").pl(px(16.)));
            }
            for (l, line) in hunk.lines.iter().enumerate() {
                let r = row(line, cx);
                #[cfg(test)]
                let r = gpui::InteractiveElement::debug_selector(r, move || {
                    format!("push-line-{i}-{h}-{l}")
                });
                #[cfg(not(test))]
                let _ = l;
                body = body.child(r);
                if line.ending == LineEnding::None {
                    let end = text(12., 400, muted, "No newline at end of file").pl(px(64.));
                    #[cfg(test)]
                    let end =
                        gpui::InteractiveElement::debug_selector(end, || "push-no-newline".into());
                    body = body.child(end);
                }
            }
        }
        col = col.child(body);
    }
    #[cfg(test)]
    let col = gpui::InteractiveElement::debug_selector(col, move || format!("push-file-{i}"));
    col.into_any_element()
}

fn row(line: &PushLine, cx: &App) -> gpui::Div {
    let states = States::current(cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let (sign, fg, bg) = match (line.old, line.new) {
        (Some(_), None) => (
            "−",
            states.diff_del_foreground.0,
            states.diff_del_background.0,
        ),
        (None, Some(_)) => (
            "+",
            states.diff_add_foreground.0,
            states.diff_add_background.0,
        ),
        _ => ("", muted, states.code_background.0),
    };
    let number = line
        .new
        .or(line.old)
        .map_or_else(String::new, |n| n.to_string());
    h_flex()
        .items_start()
        .w_full()
        .bg(bg)
        .child(
            text(12., 400, states.foreground_subtle.0, number)
                .mono()
                .line_height(px(20.))
                .w(px(48.))
                .pr(px(16.))
                .text_right()
                .flex_none(),
        )
        .child(
            text(12., 400, fg, sign)
                .mono()
                .line_height(px(20.))
                .w(px(16.))
                .flex_none(),
        )
        // gpui's own text: it keeps spaces and breaks a token wider than the row between its
        // characters, so nothing is cut. Flow's wrapping, kept for the few long values above,
        // takes about three times the memory over a whole push (938 against 273 MB at the bound).
        .child(
            text(12., 400, theme.foreground, visible(&line.text))
                .mono()
                .line_height(px(20.))
                .min_h(px(20.))
                .min_w_0()
                .flex_1(),
        )
        .when(line.ending == LineEnding::CrLf, |s| {
            let crlf = text(12., 400, muted, "CRLF").mono().pr(px(16.)).flex_none();
            #[cfg(test)]
            let crlf = gpui::InteractiveElement::debug_selector(crlf, || "push-crlf".into());
            s.child(crlf)
        })
}
